#!/usr/bin/env python3
"""Behavioral tests for the network auditor's packet and syscall decisions."""
import datetime as dt
import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch
import subprocess
spec=importlib.util.spec_from_file_location('leakcheck',Path(__file__).with_name('leakcheck.py'))
check=importlib.util.module_from_spec(spec);spec.loader.exec_module(check)
RELAY=('192.0.2.7',443)
class AuditTests(unittest.TestCase):
    def test_proc_ipv4_uses_kernel_word_order_and_exact_inode(self):
        table='header\n0: 0100007F:ABCD 070200C0:01BB 01 0:0 00:0 0 10001 0 42\n'
        self.assertEqual(check.socket_rows(table,'tcp',{'42'})[0]['remote'],RELAY)
        self.assertEqual(check.socket_rows(table,'tcp',{'43'}),[])
        self.assertEqual(check.socket_rows(table,'tcp',uid=10002),[])
    def test_proc_ipv6_is_decoded_per_word(self):
        self.assertEqual(check.proc_address('00000000000000000000000001000000:01BB',6),('::1',443))
    def test_ipv4_mapped_ipv6_matches_the_same_ipv4_relay(self):
        self.assertEqual(check.proc_address('0000000000000000FFFF0000070200C0:01BB',6),RELAY)
        self.assertEqual(check.normalized_ip('::ffff:192.0.2.7'),RELAY[0])
    def test_relay_tcp_passes_but_udp_and_listeners_fail(self):
        row={'proto':'tcp','state':'01','remote':RELAY}
        check.check_rows([row],{RELAY})
        for changes in ({'proto':'udp'},{'state':'0A'},{'remote':('192.0.2.8',443)},{'remote':('192.0.2.7',80)}):
            with self.assertRaises(RuntimeError):check.check_rows([row|changes],{RELAY})
    def test_short_lived_udp_is_detected_in_syscalls(self):
        with self.assertRaisesRegex(RuntimeError,'UDP'):
            check.syscall_endpoints('2 socket(AF_INET6, SOCK_DGRAM|SOCK_CLOEXEC, IPPROTO_IP) = 8\n2 close(8) = 0')
    def test_syscalls_decode_ipv4_ipv6_and_deny_undecodable_connect(self):
        trace='3 connect(8, {sa_family=AF_INET, sin_port=htons(443), sin_addr=inet_addr("192.0.2.7")}, 16) = -1 EINPROGRESS\n'
        self.assertEqual(check.syscall_endpoints(trace),{RELAY})
        self.assertEqual(check.syscall_endpoints('connect(8, {sa_family=AF_INET6, sin6_port=htons(443), inet_pton(AF_INET6, "::1", &x)}, 28) = 0'),{('::1',443)})
        with self.assertRaises(RuntimeError):check.syscall_endpoints('connect(3, {sa_family=AF_INET6, ???}, 28)')
    def test_catalog_rejects_stale_or_empty_and_includes_directory_port(self):
        doc={'relays_published':dt.datetime.now(dt.timezone.utc).strftime('%Y-%m-%d %H:%M:%S'),'relays':[{'running':True,'or_addresses':['192.0.2.7:443'],'dir_address':'192.0.2.7:80'}]}
        self.assertEqual(check.endpoints(doc),{RELAY,('192.0.2.7',80)})
        with self.assertRaises(RuntimeError):check.endpoints(doc|{'relays':[]})
        with self.assertRaises(RuntimeError):check.endpoints(doc|{'relays_published':'2020-01-01 00:00:00'})
    def test_capture_rejects_non_relay_tcp_and_udp_for_the_process_port(self):
        for packet,good in [('127.0.0.1\t\t1234\t\t192.0.2.7\t\t443\t',True),('127.0.0.1\t\t1234\t\t192.0.2.8\t\t443\t',False),('127.0.0.1\t\t\t1234\t192.0.2.7\t\t\t443',False)]:
            result=subprocess.CompletedProcess([],0,stdout=packet+'\n')
            with patch.object(check.subprocess,'run',return_value=result):
                if good:self.assertEqual(check.packet_check(Path('unused'),{('127.0.0.1',1234)},{RELAY}),1)
                else:
                    with self.assertRaises(RuntimeError):check.packet_check(Path('unused'),{('127.0.0.1',1234)},{RELAY})
    def test_only_a_run_that_played_what_was_asked_is_evidence(self):
        check.played_check(0,'played')
        # Dead, timed out, stopped by the auditor before the film was played,
        # ready and no more, crashed: none of them shows playback.
        for code,last in [(2,'dead'),(3,'timeout'),(1,'interrupted'),(-2,'interrupted'),(0,'ready'),(-11,'played'),(0,None)]:
            with self.assertRaisesRegex(RuntimeError,'did not play'):check.played_check(code,last)
    def test_a_capture_that_dropped_packets_is_not_the_whole_wire(self):
        account="Capturing on 'x'\nPackets captured: 4\nPackets received/dropped on interface 'x': 4/0 (pcap:0/dumpcap:0/flushed:0/ps_ifdrop:0) (100.0%)\n"
        check.capture_complete(account)
        with self.assertRaisesRegex(RuntimeError,'dropped'):check.capture_complete(account.replace('4/0','9/5'))
        with self.assertRaisesRegex(RuntimeError,'account'):check.capture_complete("Capturing on 'x'\n")
    def test_trap_addresses_are_this_machines_own_that_tor_cannot_reach(self):
        listing=json.dumps([{'addr_info':[
            {'family':'inet','local':'192.168.7.10','scope':'global'},
            {'family':'inet','local':'198.51.100.4','scope':'global'},
            {'family':'inet6','local':'fd12:3456::10','scope':'global'},
            {'family':'inet6','local':'2001:db8::10','scope':'global'},
            {'family':'inet6','local':'fe80::1','scope':'link'}]}])
        # A public address (the documentation ranges stand in for one) can be
        # reached by a Tor exit, and an IPv6 link-local one cannot be named
        # as a peer: neither is a trap.
        self.assertEqual(check.own_addresses(listing),['192.168.7.10','fd12:3456::10'])
        self.assertEqual(check.own_addresses('[]'),[])
    def test_a_machine_whose_addresses_cannot_be_listed_is_not_audited(self):
        with patch.object(check.shutil,'which',return_value=None):
            with self.assertRaisesRegex(RuntimeError,'addresses'):check.interface_addresses('x')
        failed=subprocess.CompletedProcess([],1,stdout='')
        with patch.object(check.shutil,'which',return_value='/sbin/ip'),patch.object(check.subprocess,'run',return_value=failed):
            with self.assertRaisesRegex(RuntimeError,'addresses'):check.interface_addresses('x')
    def test_loopback_traps_cover_both_families_where_the_machine_has_them(self):
        hosts=check.loopback_addresses()
        self.assertEqual(hosts[0],'127.0.0.1')
        self.assertTrue(set(hosts)<={'127.0.0.1','::1'})
        trap=check.Trap(hosts)
        try:
            trap.self_test()
            self.assertEqual((len(trap.addresses()),trap.hits()),(len(hosts),0))
        finally:trap.close()
    def test_empty_or_unattributable_capture_never_passes(self):
        with patch.object(check.subprocess,'run',return_value=subprocess.CompletedProcess([],0,stdout='')):
            with self.assertRaises(RuntimeError):check.packet_check(Path('unused'),set(),{RELAY})
    def test_bootstrap_fallbacks_are_exact_pinned_endpoints(self):
        fallbacks=check.bootstrap_endpoints()
        self.assertGreater(len(fallbacks),100)
        address,port=next(iter(fallbacks))
        check.check_rows([{'proto':'tcp','state':'01','remote':(address,port)}],fallbacks)
        with self.assertRaises(RuntimeError):
            check.check_rows([{'proto':'tcp','state':'01','remote':(address,65535 if port != 65535 else 65534)}],fallbacks)
    def test_modified_fallback_snapshot_or_dependency_pin_is_rejected(self):
        import tempfile
        with tempfile.TemporaryDirectory() as folder:
            snapshot=Path(folder)/'fallbacks.json';snapshot.write_text('{}')
            with self.assertRaisesRegex(RuntimeError,'fallback'):
                check.bootstrap_endpoints(snapshot=snapshot)
            lock=Path(folder)/'Cargo.lock';lock.write_text('[[package]]\nname="tor-dircommon"\nversion="0.0.0"\nchecksum="wrong"\n')
            with self.assertRaisesRegex(RuntimeError,'dependency'):
                check.bootstrap_endpoints(lockfile=lock)
    def test_real_capture_ignores_icmp_quoting_an_unrelated_udp_packet(self):
        import shutil,socket,struct,tempfile
        if not shutil.which('tshark'):self.skipTest('tshark is required for the real-pcap regression')
        def ip_packet(src,dst,proto,payload):
            return struct.pack('!BBHHHBBH4s4s',0x45,0,20+len(payload),0,0,64,proto,0,socket.inet_aton(src),socket.inet_aton(dst))+payload
        tcp=struct.pack('!HHIIBBHHH',1234,443,1,1,0x50,0x10,8192,0,0)
        good=ip_packet('127.0.0.1','192.0.2.7',6,tcp)
        udp=struct.pack('!HHHH',9999,53,8,0)
        quoted=ip_packet('127.0.0.1','192.0.2.8',17,udp)
        icmp=ip_packet('192.0.2.9','127.0.0.1',1,bytes([3,3,0,0,0,0,0,0])+quoted)
        with tempfile.TemporaryDirectory() as folder:
            capture=Path(folder)/'control.pcap'
            with capture.open('wb') as out:
                out.write(struct.pack('<IHHIIII',0xa1b2c3d4,2,4,0,0,65535,101))
                for packet in (good,icmp):
                    out.write(struct.pack('<IIII',0,0,len(packet),len(packet)));out.write(packet)
            self.assertEqual(check.packet_check(capture,{('127.0.0.1',1234)},{RELAY}),1)
    # --- peers are reached only through Tor ---
    PEER=('198.51.100.4',51413)
    def _capture(self,*lines):
        return patch.object(check.subprocess,'run',return_value=subprocess.CompletedProcess([],0,stdout='\n'.join(lines)+'\n'))
    def test_a_packet_to_or_from_a_swarm_peer_fails(self):
        for line in ('203.0.113.9\t\t40000\t\t198.51.100.4\t\t51413\t',   # TCP to the peer
                     '198.51.100.4\t\t51413\t\t203.0.113.9\t\t40000\t',   # TCP from the peer
                     '203.0.113.9\t\t\t40000\t198.51.100.4\t\t\t51413'):  # UDP to the peer
            with self._capture(line):
                with self.assertRaisesRegex(RuntimeError,'peer'):
                    check.peer_packet_check(Path('unused'),{self.PEER},{RELAY})
    def test_a_packet_to_a_peers_host_passes_only_on_a_relay_endpoint(self):
        relay_there=('198.51.100.4',9001)
        with self._capture('203.0.113.9\t\t40000\t\t198.51.100.4\t\t9001\t'):
            self.assertEqual(check.peer_packet_check(Path('unused'),{self.PEER},{RELAY,relay_there}),1)
        with self._capture('203.0.113.9\t\t40000\t\t198.51.100.4\t\t9002\t'):
            with self.assertRaisesRegex(RuntimeError,'peer'):
                check.peer_packet_check(Path('unused'),{self.PEER},{RELAY,relay_there})
    def test_packets_to_relays_and_strangers_are_not_peer_traffic(self):
        with self._capture('203.0.113.9\t\t40000\t\t192.0.2.7\t\t443\t','203.0.113.9\t\t40001\t\t192.0.2.99\t\t80\t'):
            self.assertEqual(check.peer_packet_check(Path('unused'),{self.PEER},{RELAY}),2)
    def test_a_peer_that_is_itself_a_relay_endpoint_is_tor_traffic(self):
        with self._capture('203.0.113.9\t\t40000\t\t192.0.2.7\t\t443\t'):
            self.assertEqual(check.peer_packet_check(Path('unused'),{RELAY},{RELAY}),1)
    def test_a_connect_call_to_a_peer_is_reported_as_peer_traffic(self):
        trace='3 connect(8, {sa_family=AF_INET, sin_port=htons(51413), sin_addr=inet_addr("198.51.100.4")}, 16) = -1 EINPROGRESS\n'
        with self.assertRaisesRegex(RuntimeError,'peer'):
            check.peer_connect_check(check.syscall_endpoints(trace),{self.PEER},{RELAY})
        check.peer_connect_check({RELAY},{self.PEER},{RELAY})
        check.peer_connect_check({RELAY},{RELAY},{RELAY})
    def test_a_local_name_lookup_is_detected(self):
        for line in ('5 openat(AT_FDCWD, "/etc/resolv.conf", O_RDONLY|O_CLOEXEC) = 9',
                     '5 openat(AT_FDCWD, "/etc/hosts", O_RDONLY|O_CLOEXEC) = 9',
                     '5 open("/etc/gai.conf", O_RDONLY|O_CLOEXEC) = -1 ENOENT (No such file or directory)',
                     '5 connect(9, {sa_family=AF_UNIX, sun_path="/run/systemd/resolve/io.systemd.Resolve"}, 42) = 0',
                     '5 connect(9, {sa_family=AF_UNIX, sun_path="/run/avahi-daemon/socket"}, 26) = 0'):
            self.assertEqual(check.name_lookups(line+'\n'),1,line)
        benign=('5 openat(AT_FDCWD, "/etc/ssl/certs/ca.pem", O_RDONLY) = 9\n'
                '5 openat(AT_FDCWD, "/home/u/.cache/x/hosts", O_RDONLY) = 9\n'
                '5 openat(AT_FDCWD, "/etc/nsswitch.conf", O_RDONLY) = 9\n'
                '5 connect(9, {sa_family=AF_UNIX, sun_path="/var/run/nscd/socket"}, 110) = -1 ENOENT\n'
                '5 connect(8, {sa_family=AF_INET, sin_port=htons(443), sin_addr=inet_addr("192.0.2.7")}, 16) = 0\n')
        self.assertEqual(check.name_lookups(benign),0)
    def test_the_trap_counts_tcp_and_udp_and_its_self_test_leaves_it_clean(self):
        import socket,time
        trap=check.Trap(['127.0.0.1'])
        try:
            trap.self_test()
            self.assertEqual(trap.hits(),0)
            (host,port),=trap.addresses()
            socket.create_connection((host,port),timeout=2).close()
            datagram=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
            datagram.sendto(b'x',(host,port));datagram.close()
            until=time.monotonic()+2
            while trap.hits()<2 and time.monotonic()<until:time.sleep(.02)
            self.assertEqual(trap.hits(),2)
        finally:trap.close()
    def test_trap_peers_must_have_been_tried_and_must_see_nothing(self):
        trap=[('127.0.0.1',5000)]
        with self.assertRaisesRegex(RuntimeError,'never tried'):check.trap_check(trap,{self.PEER},0)
        with self.assertRaisesRegex(RuntimeError,'outside Tor'):check.trap_check(trap,{('127.0.0.1',5000)},1)
        check.trap_check(trap,{('127.0.0.1',5000),self.PEER},0)
    def test_a_device_trap_counts_only_the_traps_the_device_reached(self):
        a=('192.168.7.2',5000);b=('fd00::2',5001)
        both={'tcp':1,'udp':1}
        # The device reached the first by a connection and by a datagram,
        # and the second not at all: it has no IPv6. That trap would stay
        # empty whatever the companion did, and is not counted.
        self.assertEqual(check.reachable_traps({a:both},[a,b]),[a])
        self.assertEqual(check.reachable_traps({a:both,b:both},[a,b]),[a,b])
        # A connection alone does not show that a datagram could arrive.
        self.assertEqual(check.reachable_traps({a:{'tcp':1},b:{'udp':2}},[a,b]),[])
        tried={a,self.PEER}
        self.assertEqual(check.device_trap_verdict({a:both},[a,b],tried,{}),[a])
        # No trap the device can reach: a firewall, or another network.
        for control in ({}, {a:{'tcp':1}}):
            with self.assertRaisesRegex(RuntimeError,'cannot reach'):check.device_trap_verdict(control,[a,b],tried,{})
        # The trap that counts has to have been tried by the companion...
        with self.assertRaisesRegex(RuntimeError,'never tried'):check.device_trap_verdict({a:both},[a,b],{self.PEER},{})
        with self.assertRaisesRegex(RuntimeError,'never tried'):check.device_trap_verdict({a:both,b:both},[a,b],tried,{})
        # ...and whatever arrives at any trap after the control is a leak.
        with self.assertRaisesRegex(RuntimeError,'outside Tor'):check.device_trap_verdict({a:both},[a,b],tried,{a:{'tcp':1}})
        with self.assertRaisesRegex(RuntimeError,'outside Tor'):check.device_trap_verdict({a:both},[a,b],tried,{b:{'udp':1}})
    def test_the_device_control_sends_a_connection_and_a_datagram_and_returns(self):
        tcp,udp=check.device_control_commands('192.168.7.2',5000)
        self.assertEqual(tcp,'toybox nc -w 3 192.168.7.2 5000 </dev/null')
        # After its datagram a UDP netcat waits for an answer that never
        # comes: it has to be told to quit once its input has ended.
        self.assertEqual(udp,'echo trap | toybox nc -u -q 1 192.168.7.2 5000')
    def test_the_trap_says_which_address_was_reached_and_how(self):
        import socket,time
        trap=check.Trap(['127.0.0.1'])
        try:
            address=trap.addresses()[0]
            self.assertEqual(trap.hits_by(),{})
            socket.create_connection(address,timeout=2).close()
            with socket.socket(socket.AF_INET,socket.SOCK_DGRAM) as datagram:
                datagram.sendto(b'x',address);datagram.sendto(b'y',address)
            until=time.monotonic()+2
            while trap.hits()<3 and time.monotonic()<until: time.sleep(.02)
            self.assertEqual(trap.hits_by(),{address:{'tcp':1,'udp':2}})
            self.assertEqual(trap.hits(),3)
            # What arrived since an earlier reading.
            self.assertEqual(check.hits_since(trap.hits_by(),{address:{'tcp':1,'udp':1}}),{address:{'udp':1}})
            self.assertEqual(check.hits_since(trap.hits_by(),trap.hits_by()),{})
        finally: trap.close()
    def test_a_device_trap_needs_an_address_tor_cannot_reach(self):
        public=json.dumps([{'addr_info':[{'local':'203.0.113.9'},{'local':'2001:db8::9'}]}])
        with self.assertRaisesRegex(RuntimeError,'no trap can be set'):check.device_trap_hosts(public)
        private=json.dumps([{'addr_info':[{'local':'192.168.7.2'},{'local':'203.0.113.9'}]}])
        self.assertEqual(check.device_trap_hosts(private),['192.168.7.2'])
    def test_the_last_status_line_says_how_the_run_ended(self):
        log='not json\n{"state":"ready","tunnels_ejected":2}\n{"result":"played","tunnels_ejected":3}\n'
        self.assertEqual(check.run_outcome(log),(True,'played',3))
        self.assertEqual(check.run_outcome('{"state":"starting"}\n'),(False,None,0))
    def test_the_peers_file_reads_ipv4_and_bracketed_ipv6(self):
        import tempfile
        with tempfile.TemporaryDirectory() as folder:
            peers=Path(folder)/'peers';peers.write_text('198.51.100.4:51413\n[2001:db8::1]:6881\n\n')
            self.assertEqual(check.read_peers(peers),{self.PEER,('2001:db8::1',6881)})
            peers.write_text('not an address\n')
            with self.assertRaises(RuntimeError):check.read_peers(peers)
            with self.assertRaisesRegex(RuntimeError,'peer list'):check.read_peers(Path(folder)/'missing')
    def test_the_negative_control_passes_only_when_the_planted_packet_is_caught(self):
        caught=RuntimeError('a packet travelled between this machine and a swarm peer outside Tor (address masked)')
        self.assertEqual(check.control_verdict(caught),0)
        self.assertEqual(check.control_verdict(None),1)                          # the audit passed: not caught
        self.assertEqual(check.control_verdict(RuntimeError('relay directory is stale')),1)   # failed for another reason
    def test_a_trace_without_file_opens_proves_nothing_about_names(self):
        with self.assertRaisesRegex(RuntimeError,'proved nothing'):
            check.name_lookups('5 connect(8, {sa_family=AF_INET, sin_port=htons(443), sin_addr=inet_addr("192.0.2.7")}, 16) = 0\n',require_opens=True)
        self.assertEqual(check.name_lookups('5 openat(AT_FDCWD, "/proc/self/stat", O_RDONLY) = 9\n',require_opens=True),0)
if __name__=='__main__':unittest.main()
