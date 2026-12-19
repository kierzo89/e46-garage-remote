"""Local image writer. No serial transport or ECU programming."""
import os
import tempfile
import datetime
import json
from pathlib import Path
import ms43_store as store

ORIGINAL = '84bc1db17ab03c6aee1a515946b8e02f974282d91365a602b094c1ea6c79df47'
CAL = 65536
FULL = 524288

def checked(path):
    data, info = store.load(path)
    store.require('manifest' in info, 'Missing SHA-256 record for this file. Use the original backup and its manifest.')
    return data, info

def validate_monitor(data):
    # Supplemental 32-bit word checks for full images only. Compare; never correct.
    def u32(offset):
        return int.from_bytes(data[offset:offset+4], 'little')
    def address(offset):
        value = u32(offset)
        return value-524288 if 0x90000 <= value < 0xf0000 else value
    result = {}
    for label,table,seed,target in [('Program',458174,458162,458158),('Calibration',458190,458168,471036)]:
        value = u32(seed)
        for p in (table,table+8):
            start,end = address(p),address(p+4)
            store.require(0 <= start < end < FULL and end-start <= 65535, label+' monitor table invalid')
            for i in range(start,end-1,2):
                value += int.from_bytes(data[i:i+2],'little')
        store.require(value & 0xffffffff == u32(target),label+' monitor checksum mismatch')
        result[label] = f'{u32(target):08X}'
    return result

def run(path, cancel, progress, log, restore=False):
    path = Path(path)
    source,info = checked(path)
    expected = source
    if len(source)==FULL:
        for name,_,start,size in store.SECTIONS:
            store.require(len(set(source[start:start+size]))>16, name+' section appears blank')
        monitor=validate_monitor(source)
        log('Full image monitor checks passed')
    else:
        monitor = {}
    if restore:
        store.require(len(source)==FULL,'Select a complete 512 KiB image for local restoration.')
        cal, _ = checked(store.LIB/'MS43-7545150-430066-calibration-only.bin')
        store.require(store.sha(cal)==ORIGINAL,'Original calibration identity mismatch')
        expected = source[:-CAL]+cal
        store.verify(expected)
        monitor=validate_monitor(expected)
        log('Original calibration matched the recorded vehicle backup')
    layout=coverage(expected)
    if not restore:
        log(f"grantUser writer excludes {layout['total_excluded']:,} file bytes • local rehearsal checks the entire file")
        for section in layout['sections']:
            log('{section} • {excluded_tail} trailing bytes excluded • {non_ff_tail_bytes} differ from FF'.format(**section))
    size=len(expected)
    log(f'Local file only • {size//1024} KiB • no vehicle commands')
    store.LIB.mkdir(mode=0o700,exist_ok=True)
    parent=store.LIB/'Offline'
    parent.mkdir(mode=0o700,exist_ok=True)
    name=datetime.datetime.now().strftime('%Y%m%d-%H%M%S-%f')
    def active():
        if cancel.is_set():raise InterruptedError('Cancelled • no output published')
    with tempfile.TemporaryDirectory(dir=parent) as tmp:
        staging=Path(tmp)/'staged'
        staging.mkdir()
        target=staging/('restored.bin' if restore else 'rehearsal.tmp')
        with target.open('xb') as out:
            for i in range(0,size,4096):
                active()
                chunk=expected[i:i+4096]
                store.require(out.write(chunk)==len(chunk),'Short local write')
                progress('Writing local file',i+len(chunk),2*size,len(chunk))
            out.flush()
            os.fsync(out.fileno())
        with target.open('rb') as f:
            for i in range(0,size,4096):
                active()
                store.require(f.read(4096)==expected[i:i+4096],f'Read-back mismatch at file offset {i}')
                progress('Checking local file',size+i+4096,2*size,4096)
            store.require(not f.read(1),'Unexpected trailing data')
        actual=target.read_bytes()
        check=store.verify(actual)
        store.require(check['sha256']==store.sha(expected),'Final digest mismatch')
        store.require(path.read_bytes()==source,'Input changed during verification')
        diff=sum(a!=b for a,b in zip(source,actual))
        if restore:
            store.require(actual[:-CAL]==source[:-CAL] and actual[-CAL:]==cal,'Unexpected region changes')
            target.with_suffix('.sha256').write_text(check['sha256']+'  '+target.name+'\n')
        else:
            target.unlink()
        report=dict(mode='local restoration' if restore else 'local rehearsal',ecu_written=False,
                    source_sha256=info['sha256'],readback=check,monitor=monitor,bytes_compared=size,
                    bytes_changed=diff,hardware_validation='Not performed')
        if not restore:report['grantUser_file_coverage']=layout
        (staging/'report.json').write_text(json.dumps(report,indent=2)+'\n')
        active()
        staging.rename(parent/name)
    log(f'{size:,} bytes matched • {diff:,} changed from source')
    log(str(parent/name))
    return parent/name

def coverage(image):
    """File coverage only, based on grantUser/ms4x-flasher e92dd085, Ms43Flasher.cs."""
    store.require(len(image) in (CAL,FULL), 'Unknown image size')
    regions = [('Calibration', image[-CAL:], 65519)]
    if len(image)==FULL:
        regions.insert(0, ('Program',image[CAL:-CAL],393200))
    return dict(first_64_KiB_excluded=len(image)==FULL,
                total_excluded=len(image)-sum(n for _,_,n in regions),
                sections=[dict(section=name,covered_bytes=n,excluded_tail=len(data)-n,
                               non_ff_tail_bytes=sum(b!=255 for b in data[n:]))
                          for name,data,n in regions])
