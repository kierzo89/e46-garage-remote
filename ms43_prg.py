"""Run the MS430DS0 IDENT job against one validated DS2 reply."""
from functools import reduce
from operator import xor
import hashlib, os, subprocess, tempfile
from pathlib import Path
import ms43_store as m

ROOT = Path(__file__).resolve().parent / '.private/ediabas'
# https://github.com/radelbro/BimmerDis/blob/main/assets/example/ms430ds0.prg
SHA = '8c4714d638de8e9d765a86eec9746495883366d21126a454ab2ef28279e3a523'

def decode(reply):
    m.require(bool(m.IDENT),'Missing MS43-identification.txt.')
    m.require(reply == m.IDENT and reduce(xor, reply) == 0, 'Unexpected MS43 identification reply')
    binary = (ROOT/'MS43/ms430ds0.prg').read_bytes()
    m.require(hashlib.sha256(binary).hexdigest() == SHA, 'MS430DS0.prg checksum mismatch')
    env = dict(os.environ, MONO_PATH=str(ROOT/'runtime/usr/lib/mono/4.5'),
               MONO_CFG_DIR=str(ROOT/'runtime/etc'), LD_LIBRARY_PATH=str(ROOT/'runtime/usr/lib'))
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        prg = folder/'ms430ds0.prg'
        prg.write_bytes(binary)
        fixture = '[REQUEST]\n120400_0=12,04,00\n[RESPONSE]\n120400_0='+reply.hex(',')+'\n'
        for name in ('obd.sim','ms430ds0.sim'):
            (folder/name).write_text(fixture)
        result = subprocess.run([ROOT/'runtime/usr/bin/mono', ROOT/'EdiabasTest/EdiabasTest.exe',
            '--sgbd='+str(prg), '--cfg=Simulation=1;SimulationPath='+directory, '--job=IDENT'],
            cwd=folder, env=env, capture_output=True, text=True, timeout=10, check=True)
    output = result.stdout + result.stderr
    fields = dict(line.split(': ',1) for line in output.splitlines() if ': ' in line)
    m.require('error' not in output.lower() and fields.get('JOB_STATUS') == 'OKAY'
              and fields.get('VARIANTE') == 'MS430DS0' and fields.get('ID_BMW_NR') == '7545150',
              'MS430DS0 IDENT failed to validate the reply')
    return ('MS430DS0 • BMW {ID_BMW_NR} • {ID_MOTOR} • software {ID_SW_NR} • '
            'ECU date week {ID_DATUM_KW}, 20{ID_DATUM_JAHR}').format(**fields)
