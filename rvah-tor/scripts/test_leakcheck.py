#!/usr/bin/env python3
"""Behavioral tests for the network auditor's packet and syscall decisions."""
import datetime as dt
import importlib.util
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
    def test_deliberate_timed_interrupt_is_accepted_but_a_crash_is_not(self):
        self.assertTrue(check.audit_exit_allowed(1,True,'interrupted'))
        self.assertFalse(check.audit_exit_allowed(1,False,'interrupted'))
        self.assertFalse(check.audit_exit_allowed(1,True,'error'))
        self.assertFalse(check.audit_exit_allowed(-11,True,'interrupted'))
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
if __name__=='__main__':unittest.main()
