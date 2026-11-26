#!/usr/bin/env python3
"""Audit companion TCP/UDP against current Tor relays and pinned bootstrap fallbacks,
and prove that the swarm's peers are reached only through Tor.

Host: leakcheck.py IFACE HASH [--binary PATH] [--runtime-s N] [--play-s 90]
                              [--player-buffer-s 50] [--duration 150]
Use --running-relays-only to reproduce the original stricter catalog check.
Device: leakcheck.py --device [--pid N | --package com.rvah.tor]
Device trap: leakcheck.py --device-trap IFACE HASH --binary DEVICE_CLI
                              [--runtime-s N] [--play-s 90] [--duration 300]

On the host the companion plays the film through its tunnel pool while four
things are checked beside the relay catalog:
  * trap peers: listeners on this machine's own addresses that Tor cannot
    reach (loopback and the capture interface's private addresses, IPv4 and
    IPv6) are given to the companion as peers; it must try them and nothing
    may arrive;
  * the real peers: no packet in the whole capture, in either direction, and
    no connect call, may involve an address the companion dialled as a peer;
  * names: the companion must not look a name up with the system resolver;
  * no UDP socket and no listener, as before.

The run is evidence only if the companion played the film for the time
asked: one that died, timed out or was stopped before that fails the audit.
The packet check covers the capture interface, and fails if the capture
dropped packets; the connect calls are traced on every interface.

On a device there is no packet capture without root. The device trap is
what sees every packet there: the companion CLI plays the film on the device
($ANDROID_SERIAL) with trap peers that are this machine's addresses on the
network both share (IFACE). The device first connects to each trap directly,
to show that it could; after that nothing may arrive. The CLI's sockets are
sampled meanwhile as in --device. The CLI and its files are removed from the
device afterwards.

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
import selectors
import shutil
import signal
import socket
import subprocess
import threading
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


class Trap:
    """Listeners on this machine's own addresses. Tor cannot reach them, so
    whatever arrives here was sent around it."""
    def __init__(self,hosts):
        self._selector=selectors.DefaultSelector();self._sockets=[];self._addresses=[]
        self._hits={};self._lock=threading.Lock();self._closed=False
        for host in hosts:
            family=socket.AF_INET6 if ':' in host else socket.AF_INET
            tcp=socket.socket(family,socket.SOCK_STREAM)
            tcp.bind((host,0));tcp.listen(64);tcp.setblocking(False)
            port=tcp.getsockname()[1]
            udp=socket.socket(family,socket.SOCK_DGRAM)
            udp.bind((host,port));udp.setblocking(False)
            self._selector.register(tcp,selectors.EVENT_READ,'tcp')
            self._selector.register(udp,selectors.EVENT_READ,'udp')
            self._sockets+=[tcp,udp];self._addresses.append((normalized_ip(host),port))
        self._thread=threading.Thread(target=self._watch,daemon=True);self._thread.start()
    def _watch(self):
        while not self._closed:
            for key,_ in self._selector.select(timeout=.1):
                try:
                    if key.data=='tcp':
                        connection,_=key.fileobj.accept();connection.close()
                    else: key.fileobj.recvfrom(64)
                except OSError: continue
                name=key.fileobj.getsockname();address=(normalized_ip(name[0]),name[1])
                with self._lock:
                    kinds=self._hits.setdefault(address,{});kinds[key.data]=kinds.get(key.data,0)+1
    def addresses(self): return list(self._addresses)
    def hits(self):
        with self._lock: return sum(count for kinds in self._hits.values() for count in kinds.values())
    def hits_by(self):
        """What arrived, by trap address and by kind ('tcp', 'udp')."""
        with self._lock: return {address:dict(kinds) for address,kinds in self._hits.items()}
    def self_test(self):
        """A direct connection and a datagram to each address must be seen."""
        for host,port in self._addresses:
            socket.create_connection((host,port),timeout=2).close()
            family=socket.AF_INET6 if ':' in host else socket.AF_INET
            with socket.socket(family,socket.SOCK_DGRAM) as datagram: datagram.sendto(b'trap',(host,port))
        until=time.monotonic()+2
        while self.hits()<2*len(self._addresses) and time.monotonic()<until: time.sleep(.02)
        if self.hits()!=2*len(self._addresses): raise RuntimeError('the trap does not see a direct connection')
        with self._lock: self._hits={}
    def close(self):
        self._closed=True;self._thread.join(timeout=2)
        for item in self._sockets:
            try: self._selector.unregister(item)
            except (KeyError,ValueError): pass
            item.close()
        self._selector.close()


# Addresses a Tor exit cannot reach: private, shared and IPv4 link-local
# ranges, and IPv6 unique local addresses. A public address can be reached
# from an exit, so a listener on it would see Tor's own traffic; an IPv6
# link-local address cannot be named as a peer.
UNREACHABLE=[ipaddress.ip_network(net) for net in ('10.0.0.0/8','172.16.0.0/12','192.168.0.0/16','100.64.0.0/10','169.254.0.0/16','fc00::/7')]
def own_addresses(listing):
    """From `ip -j addr`: this machine's addresses that Tor cannot reach."""
    found=[]
    for link in json.loads(listing or '[]'):
        for info in link.get('addr_info',[]):
            try: address=ipaddress.ip_address(info.get('local',''))
            except ValueError: continue
            if any(address in net for net in UNREACHABLE): found.append(str(address))
    return found


def interface_addresses(interface):
    """This machine's addresses on the capture interface that can be traps.
    Not being able to list them is a failure: the audit would go on with
    fewer traps than it says."""
    unlisted=RuntimeError("cannot list this machine's addresses on the capture interface: the traps could not be set")
    if not shutil.which('ip'): raise unlisted
    result=subprocess.run(['ip','-j','addr','show','dev',interface],capture_output=True,text=True)
    if result.returncode: raise unlisted
    return own_addresses(result.stdout)


def loopback_addresses():
    """Loopback in both families, where this machine has them."""
    hosts=['127.0.0.1']
    try:
        with socket.socket(socket.AF_INET6,socket.SOCK_STREAM) as probe: probe.bind(('::1',0))
        hosts.append('::1')
    except OSError: pass
    return hosts


def capture_complete(log):
    """The capture's own account of itself must show that nothing was dropped."""
    account=re.search(r"Packets received/dropped on interface '[^']*': (\d+)/(\d+)",log)
    if not account: raise RuntimeError('the capture gave no account of itself: it cannot be shown to be whole')
    if int(account.group(2)): raise RuntimeError('the capture dropped packets: the wire was not seen whole')


def played_check(code,last_result):
    """Only a run that played what it was asked to shows anything about
    playback: not one that died, timed out, or was stopped before that."""
    if code!=0 or last_result!='played':
        raise RuntimeError('the companion did not play the film for the time asked (it ended as %s): nothing is shown about playback; a longer --duration may be needed'%(last_result or 'nothing'))


def run_outcome(text):
    """From the companion's status lines: whether it was ever ready, the
    result it ended with, and how many tunnels it ejected."""
    ready=False;last_result=None;ejected=0
    for line in text.splitlines():
        try:
            row=json.loads(line)
            ready |= row.get('state')=='ready' or row.get('result')=='ready'
            last_result=row.get('result',last_result)
            ejected=row.get('tunnels_ejected',ejected)
        except (json.JSONDecodeError,AttributeError): continue
    return ready,last_result,ejected


def read_peers(path):
    """The addresses the companion's transport was asked to dial, one a line."""
    try: text=Path(path).read_text()
    except OSError: raise RuntimeError('the companion wrote no peer list')
    peers=set()
    for line in text.split():
        host,_,port=line.rpartition(':')
        try: peers.add((normalized_ip(host.strip('[]')),int(port)))
        except ValueError: raise RuntimeError('the peer list holds something that is not an address')
    return peers


def trap_check(trap_addresses,dialled,hits):
    if hits: raise RuntimeError('a connection or datagram reached a trap peer: peer traffic went outside Tor')
    if any(address not in dialled for address in trap_addresses):
        raise RuntimeError('the trap peers were never tried: the audit proved nothing')


def peer_connect_check(targets,peers,allowed):
    """A peer that is itself a listed relay endpoint is Tor traffic."""
    if (targets&peers)-allowed: raise RuntimeError('a connect call went straight to a swarm peer (address masked)')


RESOLVER_FILES=r'"(/etc/resolv\.conf|/etc/hosts|/etc/gai\.conf)"'
RESOLVER_SOCKETS=r'sun_path="[^"]*(systemd/resolve|avahi|mdns)[^"]*"'
def name_lookups(trace,require_opens=False):
    """Signs that a name was looked up on this machine: the resolver's files
    read, or its service called. A tracker's name must go to a Tor exit.
    With `require_opens`, a trace that recorded no file open at all is an
    error: it could not have shown a lookup."""
    count=0;opens=0
    for line in trace.splitlines():
        if re.search(r'\bopen(at)?\(',line):
            opens+=1
            if re.search(RESOLVER_FILES,line): count+=1
        elif 'connect(' in line and re.search(RESOLVER_SOCKETS,line): count+=1
    if require_opens and not opens: raise RuntimeError('the trace holds no file opens: the name check proved nothing')
    return count


# The negative control: one datagram from the auditor to an address in the
# range reserved for documentation (it is routed nowhere), named to the
# companion as a peer. The audit must fail on it.
PLANTED=('192.0.2.1',9)
def control_verdict(error):
    """0 when the planted packet was caught as peer traffic, else 1."""
    if error is not None and 'swarm peer outside Tor' in str(error):
        print(json.dumps({'result':'PASS','scope':'negative control','detail':'the planted packet to a peer address was caught'}))
        return 0
    reason='the audit passed' if error is None else 'the audit failed for another reason: '+str(error)
    print('FAIL: the planted packet was not caught ('+reason+')',file=sys.stderr)
    return 1


def peer_packet_check(capture,peers,allowed):
    """Every packet of the capture, whoever sent it: none may travel between
    this machine and an address dialled as a peer. Returns the packets read."""
    result=subprocess.run(['tshark','-n','-r',str(capture),'-Y','(tcp || udp) && !icmp && !icmpv6','-E','occurrence=f','-T','fields',
        '-e','ip.src','-e','ipv6.src','-e','tcp.srcport','-e','udp.srcport',
        '-e','ip.dst','-e','ipv6.dst','-e','tcp.dstport','-e','udp.dstport'],capture_output=True,text=True,check=True)
    hosts={host for host,_ in peers}
    count=0
    for line in result.stdout.splitlines():
        cells=line.split('\t')
        if len(cells)!=8: continue
        src,src6,tcp,udp,dst,dst6,dport,uport=cells
        try:
            source=(normalized_ip(src or src6),int(tcp or udp))
            target=(normalized_ip(dst or dst6),int(dport or uport))
        except ValueError: continue
        count+=1
        for end in (source,target):
            if end in peers and end not in allowed:
                raise RuntimeError('a packet travelled between this machine and a swarm peer outside Tor (address masked)')
        if target[0] in hosts and target not in allowed:
            raise RuntimeError('a packet went to a swarm peer\'s host on a port that is no relay (address masked)')
    return count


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


def host(args,allowed):
    for program in ('dumpcap','tshark','ss','strace'):
        if not shutil.which(program): raise RuntimeError(f'missing prerequisite: {program}')
    binary=Path(args.binary).resolve()
    if not binary.is_file(): raise RuntimeError('companion CLI binary is missing')
    if not re.fullmatch(r'[0-9a-fA-F]{40}',args.info_hash or ''): raise RuntimeError('a 40-digit info hash is required')
    with tempfile.TemporaryDirectory(prefix='rvah-leakcheck-') as tmp:
        tmp=Path(tmp); os.chmod(tmp,0o700)
        trace=tmp/'syscalls';capture=tmp/'capture.pcapng';peer_list=tmp/'peers'
        cap=None;process=None;ports=set();seen=set();ready=False;samples=0;last_result=None;ejected=0
        lan=interface_addresses(args.interface)
        if not lan: print('note: the capture interface has no private address; only loopback traps are set',file=sys.stderr)
        trap=Trap(loopback_addresses()+lan)
        with (tmp/'capture.log').open('w+') as caplog, (tmp/'cli.log').open('w+') as log:
            try:
                trap.self_test()
                playing=['--play-s',str(args.play_s),'--player-buffer-s',str(args.player_buffer_s),'--audit-peers',str(peer_list)]
                if args.runtime_s: playing+=['--runtime-s',str(args.runtime_s)]
                for host_,port_ in trap.addresses(): playing+=['--peer',f'[{host_}]:{port_}' if ':' in host_ else f'{host_}:{port_}']
                if args.plant_leak: playing+=['--peer','%s:%d'%PLANTED]
                cap=subprocess.Popen(['dumpcap','-q','-i',args.interface,'-s','128','-w',str(capture)],stdout=caplog,stderr=caplog,start_new_session=True)
                for _ in range(50):
                    if cap.poll() is not None: raise RuntimeError('packet capture could not start')
                    if capture.exists() and capture.stat().st_size: break
                    time.sleep(.1)
                else: raise RuntimeError('packet capture did not become ready')
                # Strings are kept so that file and socket paths can be read; the
                # trace is private and deleted with the folder.
                process=subprocess.Popen(['strace','-f','-qq','-s','256','-e','trace=socket,connect,bind,listen,open,openat',
                    '-o',str(trace),str(binary),'start','--state',str(tmp/'state'),'--cache',str(tmp/'cache'),
                    '--info-hash',args.info_hash,'--timeout-s',str(args.duration+10)]+playing,stdout=log,stderr=log,start_new_session=True)
                until=time.monotonic()+args.duration
                if args.plant_leak:
                    with socket.socket(socket.AF_INET,socket.SOCK_DGRAM) as planted: planted.sendto(b'rvah-tor audit control',PLANTED)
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
                stop_group(process);stop_group(cap)
                trap_hits=trap.hits();trap_addresses=trap.addresses();trap.close()
            if process is None: raise RuntimeError('companion process never started')
            trace_text=trace.read_text()
            trace_targets=syscall_endpoints(trace_text)
            if not trace_targets: raise RuntimeError('no internet connect syscall was audited')
            # The peers first, so that a leak to one is named as what it is.
            peers=read_peers(peer_list)
            trap_check(trap_addresses,peers,trap_hits)
            swarm=peers-set(trap_addresses)
            if len(swarm)<5: raise RuntimeError('too few swarm peers were dialled for the audit to mean anything')
            peer_connect_check(trace_targets,peers,allowed)
            lookups=name_lookups(trace_text,require_opens=True)
            if lookups: raise RuntimeError('the companion looked a name up on this machine instead of through Tor')
            examined=peer_packet_check(capture,swarm,allowed)
            caplog.seek(0);capture_complete(caplog.read())
            if trace_targets-allowed: raise RuntimeError('syscall attempted a non-relay TCP connection (address masked)')
            if not seen or not samples: raise RuntimeError('no live companion sockets were observed')
            packets=packet_check(capture,ports,allowed)
            ready,last_result,ejected=run_outcome((tmp/'cli.log').read_text())
            played_check(process.returncode,last_result)
            print(json.dumps({'result':'PASS','scope':'host CLI','socket_samples':samples,
                'relay_endpoints':len(seen),'bootstrap_fallback_endpoints':len(seen & getattr(args,'fallbacks',set())), 'audited_connect_endpoints':len(trace_targets),
                'attributed_packets':packets,'ready_observed':ready,'udp_sockets':0,
                'peers_dialled':len(swarm),'trap_peers':len(trap_addresses),'trap_hits':trap_hits,
                'packets_checked_against_peers':examined,'capture_drops':0,'local_name_lookups':lookups,
                'last_result':last_result,'tunnels_ejected':ejected,'addresses':'masked'}))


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


def device_trap_hosts(listing):
    """From `ip -j addr` of the interface this machine shares with the
    device: the addresses a trap can be set on."""
    hosts=own_addresses(listing)
    if not hosts: raise RuntimeError('this machine has no address on that interface that Tor cannot reach: no trap can be set for the device')
    return hosts


def hits_since(now,before):
    """What arrived at the traps between two readings of `Trap.hits_by`."""
    later={}
    for address,kinds in now.items():
        more={kind:count-before.get(address,{}).get(kind,0) for kind,count in kinds.items()}
        more={kind:count for kind,count in more.items() if count>0}
        if more: later[address]=more
    return later


def reachable_traps(control,trap_addresses):
    """The traps the device itself reached in the control, by a connection
    and by a datagram. Only those can show anything: a trap the device
    cannot reach stays empty whatever the companion does."""
    return [address for address in trap_addresses if control.get(address,{}).get('tcp') and control.get(address,{}).get('udp')]


def device_trap_verdict(control,trap_addresses,dialled,after):
    """A trap on the network this machine shares with a device shows
    something only if the device could reach it directly (the control), the
    companion was given it as a peer and tried it, and nothing arrived.
    Returns the traps that count: those the device reached in the control."""
    reached=reachable_traps(control,trap_addresses)
    if not reached: raise RuntimeError('the device cannot reach a trap directly, by a connection and by a datagram: it would stay empty whatever the companion did')
    # Anything at any trap after the control is a leak, also at one that
    # did not count.
    trap_check(reached,dialled,sum(count for kinds in after.values() for count in kinds.values()))
    return reached


def device_control_commands(host,port):
    """What the device runs to show that it can reach a trap directly: one
    connection, and one datagram. The second quits a second after its
    input ends; without that a UDP netcat waits for an answer for good."""
    return [f'toybox nc -w 3 {host} {port} </dev/null',f'echo trap | toybox nc -u -q 1 {host} {port}']


DEVICE_DIR='/data/local/tmp/rvah-tor-audit'
def device_trap(args,allowed):
    serial=os.environ.get('ANDROID_SERIAL')
    if not serial: raise RuntimeError('ANDROID_SERIAL must name the intended device')
    for program in ('adb','ip'):
        if not shutil.which(program): raise RuntimeError(f'missing prerequisite: {program}')
    binary=Path(args.binary).resolve()
    if not binary.is_file(): raise RuntimeError('the companion CLI built for the device is missing (--binary)')
    if not args.interface: raise RuntimeError('the interface this machine shares with the device is required')
    if not re.fullmatch(r'[0-9a-fA-F]{40}',args.info_hash or ''): raise RuntimeError('a 40-digit info hash is required')
    listing=subprocess.run(['ip','-j','addr','show','dev',args.interface],capture_output=True,text=True)
    if listing.returncode: raise RuntimeError("cannot list this machine's addresses on that interface: the traps could not be set")
    trap=Trap(device_trap_hosts(listing.stdout));process=None;seen=set();samples=0;scope=None
    quiet=dict(stdin=subprocess.DEVNULL,capture_output=True,text=True)
    with tempfile.TemporaryDirectory(prefix='rvah-leakcheck-') as tmp:
        tmp=Path(tmp); os.chmod(tmp,0o700)
        try:
            trap.self_test()
            # The control: the device itself connects straight to each trap,
            # and sends it a datagram.
            for host_,port_ in trap.addresses():
                for command in device_control_commands(host_,port_):
                    try: subprocess.run(['adb','-s',serial,'shell',command],timeout=30,**quiet)
                    # A control that hangs has shown nothing: the trap's own count decides.
                    except subprocess.TimeoutExpired: pass
            time.sleep(.5);control=trap.hits_by()
            adb_shell(serial,f'umask 077; rm -rf {DEVICE_DIR}; mkdir -p {DEVICE_DIR}')
            if subprocess.run(['adb','-s',serial,'push',str(binary),f'{DEVICE_DIR}/rvah-tor-cli'],timeout=600,**quiet).returncode:
                raise RuntimeError('the companion CLI could not be put on the device')
            adb_shell(serial,f'chmod 700 {DEVICE_DIR}/rvah-tor-cli')
            playing=f'--play-s {args.play_s} --player-buffer-s {args.player_buffer_s} --audit-peers {DEVICE_DIR}/peers'
            if args.runtime_s: playing+=f' --runtime-s {args.runtime_s}'
            for host_,port_ in trap.addresses(): playing+=' --peer '+(f'[{host_}]:{port_}' if ':' in host_ else f'{host_}:{port_}')
            before=udp_count(serial)
            with (tmp/'cli.log').open('w+') as log:
                process=subprocess.Popen(['adb','-s',serial,'shell',f'cd {DEVICE_DIR} && ./rvah-tor-cli start --state {DEVICE_DIR}/state --cache {DEVICE_DIR}/cache '
                    f'--info-hash {args.info_hash} --timeout-s {args.duration+10} {playing}'],stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.DEVNULL)
                until=time.monotonic()+args.duration+args.play_s+60;pid=None
                while process.poll() is None and time.monotonic()<until:
                    if pid is None:
                        found=subprocess.run(['adb','-s',serial,'shell','pidof rvah-tor-cli'],timeout=15,**quiet).stdout.split()
                        if len(found)==1 and found[0].isdigit(): pid=int(found[0])
                    else:
                        try: rows,scope=device_snapshot(serial,pid,None)
                        except RuntimeError:
                            # It may have just finished: adb reports that a moment later.
                            try: process.wait(timeout=5)
                            except subprocess.TimeoutExpired: raise RuntimeError('the companion process on the device could not be read')
                            break
                        check_rows(rows,allowed);samples+=1
                        seen.update(tuple(row['remote']) for row in rows if row['remote'][1])
                    time.sleep(.5)
                if process.poll() is None: raise RuntimeError('the companion did not finish on the device in the time given; a longer --duration may be needed')
                log.seek(0);ready,last_result,ejected=run_outcome(log.read())
            played_check(process.returncode,last_result)
            delta=udp_count(serial)-before
            (tmp/'peers').write_text(adb_shell(serial,f'cat {DEVICE_DIR}/peers'))
            peers=read_peers(tmp/'peers')
            reached=device_trap_verdict(control,trap.addresses(),peers,hits_since(trap.hits_by(),control))
            swarm=peers-set(trap.addresses())
            if len(swarm)<5: raise RuntimeError('too few swarm peers were dialled for the audit to mean anything')
            if not seen or not samples: raise RuntimeError('no companion relay connection observed')
            print(json.dumps({'result':'PASS','scope':'device trap, sockets by '+scope,'trap_peers':len(reached),'trap_hits':0,
                'device_reached_each_trap_directly':True,'traps_the_device_cannot_reach':len(trap.addresses())-len(reached),
                'peers_dialled':len(swarm),'socket_samples':samples,
                'relay_endpoints':len(seen),'bootstrap_fallback_endpoints':len(seen & getattr(args,'fallbacks',set())),'udp_sockets':0,
                'device_udp_out_delta':delta,'ready_observed':ready,'last_result':last_result,'tunnels_ejected':ejected,'addresses':'masked',
                'limitation':'no packet capture on the device: its sockets are sampled about once a second, and only the trap sees every packet sent to it'}))
        finally:
            if process is not None and process.poll() is None: process.kill()
            subprocess.run(['adb','-s',serial,'shell',f'pkill rvah-tor-cli; rm -rf {DEVICE_DIR}'],timeout=60,**quiet)
            trap.close()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('interface',nargs='?');parser.add_argument('info_hash',nargs='?')
    parser.add_argument('--binary',default=os.environ.get('RVAH_TOR_CLI',str(Path(os.environ.get('CARGO_TARGET_DIR','target'))/'release/rvah-tor-cli')))
    parser.add_argument('--duration',type=int,default=None,help='seconds to watch (host default 150, device default 40, device trap default 300)')
    parser.add_argument('--device',action='store_true')
    parser.add_argument('--device-trap',action='store_true',help='play on the device with trap peers on this machine (IFACE is the network both share; --binary is the CLI built for the device)')
    parser.add_argument('--play-s',type=int,default=90,help='seconds of film the companion plays under audit (host)')
    parser.add_argument('--player-buffer-s',type=int,default=50,help="the player model's own buffer (host)")
    parser.add_argument('--runtime-s',type=int,help="the film's running time, which sets its bitrate (host)")
    parser.add_argument('--plant-leak',action='store_true',help='negative control: the auditor sends one datagram to a documentation address and names it as a peer; the audit must catch it (host)')
    parser.add_argument('--running-relays-only',action='store_true',help='exclude bundled Tor bootstrap fallbacks (stricter than Arti bootstrap behavior)')
    parser.add_argument('--pid',type=int);parser.add_argument('--package',default='com.rvah.tor')
    args=parser.parse_args()
    if args.duration is None: args.duration=300 if args.device_trap else 40 if args.device else 150
    if not 1<=args.duration<=3600: parser.error('duration must be between 1 and 3600 seconds')
    try:
        allowed=catalog()
        args.fallbacks=set() if args.running_relays_only else bootstrap_endpoints()
        allowed |= args.fallbacks
        if args.device_trap: device_trap(args,allowed)
        elif args.device: device(args,allowed)
        else:
            if not args.interface: raise RuntimeError('capture interface is required')
            if args.plant_leak:
                try: host(args,allowed)
                except RuntimeError as error: return control_verdict(error)
                return control_verdict(None)
            host(args,allowed)
    except KeyboardInterrupt:
        print('FAIL: audit interrupted',file=sys.stderr);return 1
    except Exception as error:
        # Exceptions from external tools/network may contain private addresses.
        safe=str(error) if isinstance(error,RuntimeError) else type(error).__name__
        print('FAIL: '+safe,file=sys.stderr);return 1
    return 0

if __name__=='__main__':sys.exit(main())
