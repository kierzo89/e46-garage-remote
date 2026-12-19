"""Exercise the CLI against a synthetic K-line port. Uses no vehicle hardware."""
import binascii
import functools
import operator
import os
import pathlib
import pty
import select
import subprocess
import sys
import tempfile

def test(mode, full=False):
    cal = bytearray(range(256))*256
    cal[0xffce:0xffde] = b'B223K_0520C03S23'
    cal[-2:] = binascii.crc_hqx(cal[:0xffce],0).to_bytes(2,'big')
    if mode == 'crc':
        cal[4] ^= 1
    if mode == 'label':
        cal[0xffce] ^= 1
    base = 0x70000
    preflight = [0x7ffce]
    if full:
        base = 0
        preflight.append(0x6ff7c)
        cal = bytearray(range(256))*1792 + cal
        cal[0x6ff7c:0x6ff88] = b'B223K_0520C0'
        for start, end, stored in [(0,0x4400,0x5ffe),(0x8000,0x6ff7c,0x6fffe)]:
            cal[stored:stored+2] = binascii.crc_hqx(cal[start:end],0).to_bytes(2,'big')
        if mode=='program':
            cal[0x10000] ^= 1
        if mode=='loader':
            cal[0x400] ^= 1
        if mode=='wrong_program':
            cal[0x6ff7c] ^= 1
    count = len(preflight) + len(cal)//16
    master, slave = pty.openpty()
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as log:
        out = pathlib.Path(tmp)/'cal.bin'
        proc = subprocess.Popen([sys.argv[1],'-p',os.ttyname(slave),'--gap-ms','0','read','--ecu','gs8604','--region','full' if full else 'cal','-o',out],stdout=log,stderr=log)
        reads = 0
        while proc.poll() is None:
            if not select.select([master],[],[],0.05)[0]:
                continue
            req = os.read(master,2)
            while len(req)<req[1]:
                req += os.read(master,req[1]-len(req))
            assert req[0]==0x32 and not functools.reduce(operator.xor,req)
            if req[2]==0:
                data = b'755270019' if mode=='part' else b'75229802H'
            else:
                assert mode!='part' and req[2:4]==bytes([6,0]) and req[7]==16
                address = int.from_bytes(req[4:7],'big')
                step = reads % count
                assert address == (preflight[step] if step<len(preflight) else base+(step-len(preflight))*16)
                offset = address - base
                data = cal[offset:offset+16]
                if mode=='short' and step==len(preflight):
                    data=data[:-1]
                # For full images flip an uncovered service byte on pass two.
                if mode=='mismatch' and reads>=count and offset==(0x4500 if full else 0):
                    data[0] ^= 1
                reads += 1
            frame = bytes([0x32,len(data)+4,0xa0])+data
            os.write(master,req+frame+bytes([functools.reduce(operator.xor,frame)]))
        log.seek(0)
        tail = log.read()[-300:]
        if mode=='valid':
            assert proc.returncode==0 and reads==count*2 and out.read_bytes()==cal, tail
        else:
            assert proc.returncode!=0 and not out.exists(),tail
            assert reads==dict(part=0,label=1,wrong_program=2,short=len(preflight)+1,loader=count,program=count,crc=count if full else count*2,mismatch=count*2)[mode],tail
        print('full' if full else 'cal',mode,'passed')
    os.close(master)
    os.close(slave)

for case in ['valid','part','label','crc','mismatch']:
    test(case)

for case in ['valid','part','label','wrong_program','short','loader','program','crc','mismatch']:
    test(case, True)
