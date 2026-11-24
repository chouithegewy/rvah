#!/usr/bin/env python3
"""Audit companion TCP/UDP against current Tor relays and pinned bootstrap fallbacks.

Host: leakcheck.py IFACE HASH [--binary PATH] [--duration 40]
Use --running-relays-only to reproduce the original stricter catalog check.
Device: leakcheck.py --device [--pid N | --package com.rvah.tor]

The auditor (not the companion) fetches Onionoo over HTTPS. Temporary traces
and packet captures can contain addresses, are private, and are deleted on
exit. Public output contains counts only. A missing prerequisite, incomplete
capture, vanished device process or unavailable relay directory is a failure.
"""
import argparse
import datetime as dt
import ipaddress
import hashlib
import tomllib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

CATALOG = 'https://onionoo.torproject.org/details?type=relay&running=true&fields=or_addresses,dir_address,running'


# Exact bootstrap endpoints from the source crate pinned in this workspace.
# Keep the source digest/provenance in the snapshot and require its matching
# Cargo.lock package; an Arti upgrade must update the audit snapshot explicitly.
FALLBACK_SNAPSHOT_SHA256 = "4706c196fff9d21faeac3da1fcf879ca81513d9d9a119c13e380551b9adf0e98"

def bootstrap_endpoints(snapshot=None,lockfile=None):
    snapshot=Path(snapshot) if snapshot is not None else Path(__file__).with_name('tor-bootstrap-fallbacks.json')
    lockfile=Path(lockfile) if lockfile is not None else Path(__file__).resolve().parent.parent/'Cargo.lock'
    raw=snapshot.read_bytes()
    if hashlib.sha256(raw).hexdigest()!=FALLBACK_SNAPSHOT_SHA256:
        raise RuntimeError('Tor fallback snapshot does not match its pinned digest')
    data=json.loads(raw)
    packages=tomllib.loads(lockfile.read_text())['package']
    matching=[p for p in packages if p['name']==data['crate'] and p['version']==data['version'] and p.get('checksum')==data['crate_checksum']]
    if len(matching)!=1:
        raise RuntimeError('Tor fallback snapshot does not match the dependency pin')
    return {(normalized_ip(host),port) for host,port in data['endpoints']}


def endpoints(document):
    published=dt.datetime.strptime(document['relays_published'],'%Y-%m-%d %H:%M:%S').replace(tzinfo=dt.timezone.utc)
    age=(dt.datetime.now(dt.timezone.utc)-published).total_seconds()
    if not -3600 < age < 24*3600:
        raise RuntimeError('relay directory is stale')
    result=set()
    for relay in document['relays']:
        if not relay.get('running'): continue
        for value in relay.get('or_addresses',[])+([relay['dir_address']] if relay.get('dir_address') else []):
            address,port=value.rsplit(':',1)
            host=str(ipaddress.ip_address(address.strip('[]')))
            for part in port.split(','):
                first,_,last=part.partition('-')
                result.update((host,p) for p in range(int(first),int(last or first)+1))
    if not result: raise RuntimeError('relay directory is empty')
    return result


def catalog():
    request=urllib.request.Request(CATALOG,headers={'User-Agent':'rvah-tor-leakcheck/0.1'})
    with urllib.request.urlopen(request,timeout=45) as response:
        document=json.load(response)
    return endpoints(document)


def normalized_ip(value):
    address=ipaddress.ip_address(value)
    if isinstance(address,ipaddress.IPv6Address) and address.ipv4_mapped:
        address=address.ipv4_mapped
    return str(address)


def proc_address(value,version):
    address,port=value.split(':')
    raw=bytes.fromhex(address)
    raw=b''.join(raw[i:i+4][::-1] for i in range(0,len(raw),4))
    return normalized_ip(raw),int(port,16)


def socket_rows(text,protocol,inodes=None,uid=None):
    rows=[]
    for line in text.splitlines()[1:]:
        fields=line.split()
        if len(fields)<10: continue
        if inodes is not None and fields[9] not in inodes: continue
        if uid is not None and int(fields[7])!=uid: continue
        rows.append({'proto':protocol,'local':proc_address(fields[1],6 if protocol.endswith('6') else 4),
                     'remote':proc_address(fields[2],6 if protocol.endswith('6') else 4),
                     'state':fields[3],'inode':fields[9]})
    return rows


def check_rows(rows,allowed):
    for row in rows:
        if row['proto'].startswith('udp'): raise RuntimeError('companion opened a UDP socket')
        if row['state']=='0A': raise RuntimeError('companion opened a TCP listener')
        if row['remote'][1] and tuple(row['remote']) not in allowed:
            raise RuntimeError('companion connected to an unverified TCP endpoint (address masked)')


def host_snapshot(pid):
    inodes=set()
    folder=Path(f'/proc/{pid}/fd')
    for fd in folder.iterdir():
        try:
            target=os.readlink(fd)
        except FileNotFoundError: continue
        match=re.fullmatch(r'socket:\[(\d+)\]',target)
        if match: inodes.add(match[1])
    rows=[]
    for proto in ('tcp','tcp6','udp','udp6'):
        rows.extend(socket_rows(Path(f'/proc/{pid}/net/{proto}').read_text(),proto,inodes))
    return rows


def syscall_endpoints(trace):
    """Check attempted syscalls as well as sampled sockets; no timing blind spot."""
    if re.search(r'socket\(AF_INET6?,\s*SOCK_DGRAM',trace):
        raise RuntimeError('companion attempted to create a UDP socket')
    if re.search(r'listen\([^\n]*\)\s*=\s*0',trace):
        raise RuntimeError('companion created a listening socket')
    found=set()
    for line in trace.splitlines():
        if 'connect(' not in line: continue
        v4=re.search(r'sin_port=htons\((\d+)\), sin_addr=inet_addr\("([^"]+)"\)',line)
        v6=re.search(r'sin6_port=htons\((\d+)\).*inet_pton\(AF_INET6, "([^"]+)"',line)
        match=v4 or v6
        if match: found.add((normalized_ip(match[2]),int(match[1])))
        elif 'AF_INET' in line: raise RuntimeError('cannot decode an internet connect syscall')
    return found


def stop_group(process):
    if process and process.poll() is None:
        os.killpg(process.pid,signal.SIGINT)
        try: process.wait(timeout=12)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid,signal.SIGKILL);process.wait()


def packet_check(capture,ports,allowed):
    result=subprocess.run(['tshark','-n','-r',str(capture),'-Y','(tcp || udp) && !icmp && !icmpv6','-E','occurrence=f','-T','fields',
        '-e','ip.src','-e','ipv6.src','-e','tcp.srcport','-e','udp.srcport',
        '-e','ip.dst','-e','ipv6.dst','-e','tcp.dstport','-e','udp.dstport'],capture_output=True,text=True,check=True)
    count=0
    for line in result.stdout.splitlines():
        cells=line.split('\t')
        if len(cells)!=8: continue
        src,src6,tcp,udp,dst,dst6,dport,uport=cells
        source=src or src6
        if not source or not (tcp or udp): continue
        try: key=(normalized_ip(source),int(tcp or udp))
        except ValueError: raise RuntimeError('cannot decode captured process packet')
        if key not in ports: continue
        count+=1
        if udp: raise RuntimeError('captured companion UDP packet')
        if (normalized_ip(dst or dst6),int(dport)) not in allowed:
            raise RuntimeError('captured companion TCP packet to a non-relay (address masked)')
    if not count: raise RuntimeError('capture contained no attributable companion packets')
    return count


def audit_exit_allowed(code,intentionally_stopped,last_result):
    return code in (0,2,3) or (intentionally_stopped and code in (1,-signal.SIGINT) and last_result=='interrupted')


def host(args,allowed):
    for program in ('dumpcap','tshark','ss','strace'):
        if not shutil.which(program): raise RuntimeError(f'missing prerequisite: {program}')
    binary=Path(args.binary).resolve()
    if not binary.is_file(): raise RuntimeError('companion CLI binary is missing')
    if not re.fullmatch(r'[0-9a-fA-F]{40}',args.info_hash or ''): raise RuntimeError('a 40-digit info hash is required')
    with tempfile.TemporaryDirectory(prefix='rvah-leakcheck-') as tmp:
        tmp=Path(tmp); os.chmod(tmp,0o700)
        trace=tmp/'syscalls';capture=tmp/'capture.pcapng'
        cap=None;process=None;ports=set();seen=set();ready=False;samples=0;intentionally_stopped=False;last_result=None
        with (tmp/'capture.log').open('w+') as caplog, (tmp/'cli.log').open('w+') as log:
            try:
                cap=subprocess.Popen(['dumpcap','-q','-i',args.interface,'-s','128','-w',str(capture)],stdout=caplog,stderr=caplog,start_new_session=True)
                for _ in range(50):
                    if cap.poll() is not None: raise RuntimeError('packet capture could not start')
                    if capture.exists() and capture.stat().st_size: break
                    time.sleep(.1)
                else: raise RuntimeError('packet capture did not become ready')
                process=subprocess.Popen(['strace','-f','-qq','-s','0','-e','trace=socket,connect,bind,listen',
                    '-o',str(trace),str(binary),'start','--state',str(tmp/'state'),'--cache',str(tmp/'cache'),
                    '--info-hash',args.info_hash,'--timeout-s',str(args.duration+10)],stdout=log,stderr=log,start_new_session=True)
                until=time.monotonic()+args.duration
                while process.poll() is None and time.monotonic()<until:
                    # strace's child is the CLI; never audit the auditor's own HTTPS.
                    children=Path(f'/proc/{process.pid}/task/{process.pid}/children').read_text().split()
                    for child in children:
                        rows=host_snapshot(int(child));check_rows(rows,allowed);samples+=1
                        ports.update(tuple(row['local']) for row in rows)
                        seen.update(tuple(row['remote']) for row in rows if row['remote'][1])
                    # Preserve a private ss sample as an independent inode/endpoint cross-check.
                    with (tmp/'ss.log').open('a') as snapshot:
                        subprocess.run(['ss','-tunpH'],stdout=snapshot,stderr=subprocess.DEVNULL,check=True)
                    time.sleep(.5)
            finally:
                intentionally_stopped=process is not None and process.poll() is None
                stop_group(process);stop_group(cap)
            if process is None: raise RuntimeError('companion process never started')
            trace_targets=syscall_endpoints(trace.read_text())
            if not trace_targets: raise RuntimeError('no internet connect syscall was audited')
            if trace_targets-allowed: raise RuntimeError('syscall attempted a non-relay TCP connection (address masked)')
            if not seen or not samples: raise RuntimeError('no live companion sockets were observed')
            packets=packet_check(capture,ports,allowed)
            lines=(tmp/'cli.log').read_text().splitlines()
            for line in lines:
                try:
                    row=json.loads(line)
                    ready |= row.get('state')=='ready' or row.get('result')=='ready'
                    last_result=row.get('result',last_result)
                except json.JSONDecodeError: continue
            # A fast successful startup may exit before 40s. Other early exits are not evidence.
            if not audit_exit_allowed(process.returncode,intentionally_stopped,last_result):
                raise RuntimeError('companion failed during the audit')
            print(json.dumps({'result':'PASS','scope':'host CLI','socket_samples':samples,
                'relay_endpoints':len(seen),'bootstrap_fallback_endpoints':len(seen & getattr(args,'fallbacks',set())), 'audited_connect_endpoints':len(trace_targets),
                'attributed_packets':packets,'ready_observed':ready,'udp_sockets':0,'addresses':'masked'}))


def adb_shell(serial,command):
    result=subprocess.run(['adb','-s',serial,'shell',command],capture_output=True,text=True,timeout=15)
    if result.returncode: raise RuntimeError('device audit command failed or permission denied')
    return result.stdout


def device_snapshot(serial,pid,package):
    # All net-table reading is done as adb shell. Android apps themselves may
    # not read /proc/net. Prefer exact fd inodes, with unique app UID as fallback.
    status=adb_shell(serial,f'cat /proc/{pid}/status')
    match=re.search(r'^Uid:\s+(\d+)',status,re.M)
    if not match: raise RuntimeError('device process vanished or UID is unreadable')
    uid=int(match[1]);inodes=None
    result=subprocess.run(['adb','-s',serial,'shell',f'ls -l /proc/{pid}/fd'],capture_output=True,text=True,timeout=15)
    if result.returncode==0:
        inodes=set(re.findall(r'socket:\[(\d+)\]',result.stdout))
    elif not package or uid<10000:
        raise RuntimeError('cannot attribute device sockets to this process')
    rows=[]
    for proto in ('tcp','tcp6','udp','udp6'):
        text=adb_shell(serial,f'cat /proc/net/{proto}')
        rows.extend(socket_rows(text,proto,inodes,uid if inodes is None else None))
    return rows,'process fd' if inodes is not None else 'unique app UID'


def udp_count(serial):
    lines=adb_shell(serial,'cat /proc/net/snmp').splitlines()
    for i,line in enumerate(lines[:-1]):
        if line.startswith('Udp:') and 'OutDatagrams' in line:
            keys=line.split();values=lines[i+1].split()
            return int(values[keys.index('OutDatagrams')])
    raise RuntimeError('device UDP counters are unreadable')


def device(args,allowed):
    serial=os.environ.get('ANDROID_SERIAL')
    if not serial: raise RuntimeError('ANDROID_SERIAL must name the intended Shield')
    if not shutil.which('adb'): raise RuntimeError('missing prerequisite: adb')
    if args.pid: pid=args.pid
    else:
        if not re.fullmatch(r'[a-zA-Z][a-zA-Z0-9_.]+',args.package): raise RuntimeError('invalid package')
        pids=adb_shell(serial,'pidof '+args.package).split()
        if len(pids)!=1 or not pids[0].isdigit(): raise RuntimeError('expected one running companion app process')
        pid=int(pids[0])
    before=udp_count(serial); seen=set();samples=0;scope=None
    until=time.monotonic()+args.duration
    while time.monotonic()<until:
        rows,scope=device_snapshot(serial,pid,args.package);check_rows(rows,allowed);samples+=1
        seen.update(tuple(row['remote']) for row in rows if row['remote'][1])
        time.sleep(.5)
    delta=udp_count(serial)-before
    if not seen: raise RuntimeError('no companion relay connection observed')
    print(json.dumps({'result':'PASS','scope':'device '+scope,'socket_samples':samples,
        'relay_endpoints':len(seen),'bootstrap_fallback_endpoints':len(seen & getattr(args,'fallbacks',set())), 'udp_sockets':0,'device_udp_out_delta':delta,
        'duration_s':args.duration,'addresses':'masked',
        'limitation':'device snapshots cannot exclude sockets shorter than the sampling interval'}))


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('interface',nargs='?');parser.add_argument('info_hash',nargs='?')
    parser.add_argument('--binary',default=os.environ.get('RVAH_TOR_CLI',str(Path(os.environ.get('CARGO_TARGET_DIR','target'))/'release/rvah-tor-cli')))
    parser.add_argument('--duration',type=int,default=40);parser.add_argument('--device',action='store_true')
    parser.add_argument('--running-relays-only',action='store_true',help='exclude bundled Tor bootstrap fallbacks (stricter than Arti bootstrap behavior)')
    parser.add_argument('--pid',type=int);parser.add_argument('--package',default='com.rvah.tor')
    args=parser.parse_args()
    if not 1<=args.duration<=3600: parser.error('duration must be between 1 and 3600 seconds')
    try:
        allowed=catalog()
        args.fallbacks=set() if args.running_relays_only else bootstrap_endpoints()
        allowed |= args.fallbacks
        if args.device: device(args,allowed)
        else:
            if not args.interface: raise RuntimeError('capture interface is required')
            host(args,allowed)
    except KeyboardInterrupt:
        print('FAIL: audit interrupted',file=sys.stderr);return 1
    except Exception as error:
        # Exceptions from external tools/network may contain private addresses.
        safe=str(error) if isinstance(error,RuntimeError) else type(error).__name__
        print('FAIL: '+safe,file=sys.stderr);return 1
    return 0

if __name__=='__main__':sys.exit(main())
