"""Local MS43 backup reader and offline verifier. No programming commands."""
import datetime
import functools
import hashlib
import json
import operator
import os
from pathlib import Path
import struct
import time
import e46

BASE=Path(__file__).resolve().parent
LIB=BASE/'ECU-backups'
LEGACY=BASE/'.private/ms43/20261218-171451'
IDENT_PATH=BASE/'MS43-identification.txt'
IDENT=bytes.fromhex(IDENT_PATH.read_text().splitlines()[-1]) if IDENT_PATH.is_file() else None
SECTIONS=[('Calibration',0x70000,0x70000,65536),('Boot',0,0,57344),('Program',0x90000,0x10000,393216)]
def require(condition,msg):
    if not condition:raise ValueError(msg)

def sha(data):
    return hashlib.sha256(data).hexdigest()

def verify(raw):
    partial=len(raw)==65536
    require(partial or len(raw)==524288,'Expected a 64 KiB calibration or 512 KiB MS43 image.')
    data=bytes(458752)+raw if partial else raw
    require(data[0x70008:0x7000e]==b'430066','Calibration is not for firmware 430066.')
    if not partial:
        require(data[0x6ffba:0x6ffc0]==b'430066','Program version mismatch.')
        require(data[0xe000:0x10000]==bytes([255])*8192,'Expected a masked MS4X backup.')
    def word(i):return struct.unpack_from('<H',data,i)[0]
    def addr(i):
        seg=word(i+2)
        return ((seg-8 if 9<=seg<=14 else seg)<<16)+word(i)
    def crc(start,end,value):
        require((458752 if partial else 0)<=start<=end<len(data),'Invalid checksum range.')
        for b in data[start:end+1]:
            value^=b
            for _ in range(8):value=(value>>1)^(0xa001 if value&1 else 0)
        return value
    checks={}
    def check(label,idx,val):
        require(word(idx)==val,label+' CRC mismatch. File left unchanged.')
        checks[label]=f'{val:04X}'
    if not partial:check('Boot',15396,crc(addr(15400),addr(15404),word(16358)))
    for name,idx,ptr in [('Program',458208,453954),('Calibration',475104,453978)]:
        if partial and name=='Program':continue
        count=word(idx+2)
        require(0<count<=32,'Invalid checksum table.')
        seed=addr(ptr) if not partial else 458764
        require(seed+2<=len(data),'Bad seed location.')
        value=word(seed)
        for j in range(count):
            i=idx+4+j*8
            value=crc(addr(i),addr(i+4),value)
        check(name,idx,value)
    return dict(size=len(raw),firmware='430066',crc=checks,sha256=sha(raw))

def load(path):
    path=Path(path)
    require(path.stat().st_size in (65536,524288),'File size must be 64 or 512 KiB.')
    data=path.read_bytes()
    report=verify(data)
    for f in (path.with_suffix('.sha256'),path.parent/'SHA256SUMS'):
        if f.is_file():
            lines=[line for line in f.read_text().splitlines() if line.strip()]
            dedicated=f==path.with_suffix('.sha256')
            if dedicated:
                require(len(lines)==1,'Invalid SHA-256 sidecar. Expected one entry.')
            matched=False
            for line in lines:
                parts=line.split(maxsplit=1)
                if len(parts)==2 and parts[1].lstrip('*')==path.name:
                    require(not matched,'Duplicate SHA-256 entries')
                    matched=True
                    require(parts[0].lower()==report['sha256'],'SHA-256 mismatch with '+f.name)
                    report['manifest']='Matched '+f.name
            require(not dedicated or matched,'SHA-256 sidecar missing the selected filename')
    return data,report

def save(data,stem):
    report=verify(data)
    LIB.mkdir(mode=0o700,exist_ok=True)
    folder=LIB/datetime.datetime.now().strftime('%Y%m%d-%H%M%S-%f')
    folder.mkdir(mode=0o700)
    out=folder/(stem+'.bin')
    tmp=folder/'image.tmp'
    with tmp.open('xb') as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    require(tmp.read_bytes()==data,'Disk read-back mismatch')
    out.with_suffix('.sha256').write_text(report['sha256']+'  '+out.name+'\n')
    out.with_suffix('.json').write_text(json.dumps(report,indent=2)+'\n')
    tmp.rename(out)
    return out

def connect():
    paths=e46.detect()
    require(len(paths)==1,'Connect one HX D-CAN adapter. Turn ignition to II, engine off.')
    return e46.serial.Serial(paths[0],9600,parity='E',timeout=.65,write_timeout=.5,exclusive=True)

def block(port,address,n):
    require(0<n<=123 and any(a<=address and address+n<=a+length for _,a,_,length in SECTIONS),'Out of scope read')
    body=b'\x12\x09\x06'+address.to_bytes(4,'big')+bytes([n])
    xor=lambda b:functools.reduce(operator.xor,b,0)
    query=body+bytes([xor(body)])
    for attempt in range(4):
        time.sleep(.25 if attempt else .012)
        port.reset_input_buffer()
        port.write(query)
        if port.read(len(query))!=query:continue
        head=port.read(3)
        if len(head)!=3 or head[0]!=18:continue
        require(head[2]==160,'ECU declined the read. Stopped.')
        if head[1]!=n+4:continue
        payload=port.read(n+1)
        if len(payload)==n+1 and xor(head+payload)==0:return payload[:-1]
    raise IOError('No valid reply. Check ignition and adapter, then resume.')

def identify(port):
    require(bool(IDENT),'Missing MS43-identification.txt. Read blocked.')
    reply=e46.body_request(port,b'\0',lambda _:None,18)
    require(reply==IDENT,'ECU identity changed. Read blocked.')
    require(block(port,0xeffba,6)==b'430066','Firmware mismatch. Read blocked.')

    return reply

def session():
    active=LIB/'.incomplete'
    if active.exists():return active
    return LEGACY if LEGACY.is_dir() and not (LIB/'.legacy-imported').exists() else active

def read(mode,cancel,progress,log):
    partial=mode=='Calibration'
    total=65536 if partial else 516096
    work=LIB/('.calibration' if partial else '.incomplete')
    LIB.mkdir(mode=0o700,exist_ok=True)
    with connect() as port:
        reply=identify(port)
        log('Matched your MS43 • 7545150 • firmware 430066')
        if mode=='Identify':
            import ms43_prg
            log(ms43_prg.decode(reply))
            return None
        if not partial and session()==LEGACY:
            import shutil
            work.mkdir(mode=0o700)
            for f in LEGACY.glob('*.part'):shutil.copyfile(f,work/f.name)
            (LIB/'.legacy-imported').touch()
        work.mkdir(mode=0o700,exist_ok=True)
        image=bytearray(b'\xff'*524288)
        done=0
        for label,address,dest,size in SECTIONS[:1] if partial else SECTIONS:
            file=work/f'{dest:05x}.part'
            cached=file.read_bytes() if file.exists() else b''
            pos=len(cached)
            require(pos<=size and (pos==size or pos%123==0),'Invalid checkpoint • archive '+str(work))
            if pos:
                log(f'{label} • checking {pos:,} saved bytes against ECU')
                for i in sorted({0,pos//2-50,pos-100}):
                    require(block(port,address+i,100)==cached[i:i+100],'Saved data differs from ECU. Archive '+str(work))
                image[dest:dest+pos]=cached
                done+=pos
                progress(label,done,total,0)
            with file.open('ab',buffering=0) as f:
                for i in range(pos,size,123):
                    if cancel.is_set():raise InterruptedError('Paused • saved blocks retained')
                    piece=block(port,address+i,min(123,size-i))
                    require(f.write(piece)==len(piece),'Incomplete disk write')
                    image[dest+i:dest+i+len(piece)]=piece
                    done+=len(piece)
                    progress(label,done,total,len(piece))
                os.fsync(f.fileno())
            for i in (0,size//2,size-100):
                require(block(port,address+i,100)==image[dest+i:dest+i+100],label+' read-back mismatch')
            if label=='Calibration':verify(bytes(image[dest:]))
            log(label+' • read-back samples matched')
        identify(port)
    log('Checking embedded CRCs and disk copy…')
    out=save(bytes(image[0x70000:] if partial else image),'MS43-430066-'+mode)
    work.rename(out.parent/'checkpoints')
    return out

def compare(raw,cancel,progress,log):
    """Compare only the readable ranges. No programming session."""
    total=65536 if len(raw)==65536 else 516096
    data=bytes(458752)+raw if total==65536 else raw
    done=0
    differing=0
    with connect() as port:
        identify(port)
        for label,addr,dest,size in SECTIONS[:1] if total==65536 else SECTIONS:
            count=0
            for i in range(0,size,123):
                if cancel.is_set():raise InterruptedError('Comparison cancelled')
                n=min(123,size-i)
                actual=block(port,addr+i,n)
                count+=sum(a!=b for a,b in zip(actual,data[dest+i:dest+i+n]))
                done+=n
                progress(label,done,total,n)
            log(f'{label} • {count:,} differing bytes')
            differing+=count
        identify(port)
    require(not differing,f'ECU differs from file in {differing:,} bytes.')
    log('Every readable byte matched.')
