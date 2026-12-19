"""Independent offline check based on grantUser/ms4x-flasher Ms43Checker.
https://github.com/grantUser/ms4x-flasher/blob/e92dd085c2782a53f841ceb840d1c034a91135e4/src/Checksum/FirmwareCheckers.cs
No serial access or file modification.
"""
import struct

def step(value):
    for _ in range(8):
        value = (value >> 1) ^ (0xa001 if value & 1 else 0)
    return value

TABLE = tuple(map(step, range(256)))

def check(image):
    if len(image) not in (65536,524288):
        raise ValueError('Invalid MS43 file size')
    tag, version = (32,8) if len(image)==65536 else (458700,458682)
    if b'111430' not in image[tag:tag+8] or image[version:version+6]!=b'430066':
        raise ValueError('MS4x profile mismatch for MS43 430066')
    cal = memoryview(image)[-65536:]
    crc, = struct.unpack_from('<H',cal,12)
    expected,count = struct.unpack_from('<HH',cal,16352)
    if not 1 <= count <= 32:
        raise ValueError('Invalid calibration table size')
    for i in range(count):
        start,end = struct.unpack_from('<II',cal,16356+8*i)
        if not 0x70000 <= start <= end <= 0x7ffff:
            raise ValueError('Unexpected calibration range')
        for byte in cal[start-0x70000:end-0x70000+1]:
            crc = TABLE[(crc ^ byte)&255] ^ (crc >> 8)
    if crc != expected:
        raise ValueError('MS4x calibration CRC mismatch')
    return f'MS4x profile • MS43 430066 • calibration CRC {crc:04X}'
