import tempfile,threading,unittest
from unittest.mock import patch,MagicMock
import ms43_store as m

@unittest.skipUnless((m.LIB/'MS43-7545150-430066-calibration-only.bin').is_file(), 'Private calibration fixture required')
class Studio(unittest.TestCase):
    def setUp(self):
        self.data=(m.BASE/'ECU-backups/MS43-7545150-430066-calibration-only.bin').read_bytes()
        tmp=tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(patch.stopall)
        patch.object(m,'LIB',m.Path(tmp.name)).start()
        patch.object(m,'identify').start()
        patch.object(m,'connect').start()
        self.cancel=threading.Event()
        self.block=patch.object(m,'block',side_effect=lambda p,a,n:self.data[a-458752:a-458752+n]).start()
        self.log=MagicMock()

    def test_pause_resume(self):
        def pause(*_):self.cancel.set()
        with self.assertRaises(InterruptedError):m.read('Calibration',self.cancel,pause,self.log)
        self.cancel.clear()
        out=m.read('Calibration',self.cancel,self.log,self.log)
        self.assertEqual(m.load(out)[0],self.data)
        m.compare(self.data,self.cancel,self.log,self.log)
        self.block.side_effect=lambda p,a,n:bytes(n)
        with self.assertRaisesRegex(ValueError,'differs'):m.compare(self.data,self.cancel,self.log,self.log)

    def test_invalid(self):
        for data in [b'',self.data[:-1],bytes(65536),bytes(524288),self.data[:16352]+b'\0\0'+self.data[16354:]]:
            with self.assertRaises(ValueError):m.save(data,'bad')
        self.assertFalse(list(m.LIB.rglob('*.bin')))

    def test_manifest(self):
        p=m.save(self.data,'backup')
        p.with_suffix('.sha256').write_text('bad  backup.bin\n')
        with self.assertRaisesRegex(ValueError,'SHA-256'):m.load(p)

    def test_wrong_checkpoint(self):
        d=m.LIB/'.calibration'
        d.mkdir()
        (d/'70000.part').write_bytes(bytes(123))
        with self.assertRaisesRegex(ValueError,'differs'):m.read('Calibration',self.cancel,self.log,self.log)

class Protocol(unittest.TestCase):
    @patch('ms43_store.time.sleep')
    def test_bad_packet(self,sleep):
        port=MagicMock()
        query=bytes.fromhex('12 09 06 00 00 00 00 01 1c')
        port.read.side_effect=[query,b'\x12\x05\xa0',b'\x00\x00']*4
        with self.assertRaises(IOError):m.block(port,0,1)
        self.assertEqual(port.write.call_count,4)
        with self.assertRaises(ValueError):m.block(port,0xe000,1)

@unittest.skipUnless((m.LIB/'MS43-7545150-430066-calibration-only.bin').is_file(), 'Private calibration fixture required')
class FullBackup(unittest.TestCase):
    def test_full_image_resume(self):
        import struct
        data=bytearray(524288)
        data[0xe000:0x10000]=b'\xff'*8192
        data[0x70000:]=(m.LIB/'MS43-7545150-430066-calibration-only.bin').read_bytes()
        data[0x6ffba:0x6ffc0]=b'430066'
        struct.pack_into('<I',data,453978,458764)
        struct.pack_into('<HII',data,458210,1,0x90000,0x9001f)
        def mock_read(port,addr,n):
            i=addr-524288 if addr>=0x90000 else addr
            return data[i:i+n]
        with tempfile.TemporaryDirectory() as d,patch.object(m,'LIB',m.Path(d)),patch.object(m,'LEGACY',m.Path(d)/'legacy'),patch.object(m,'connect'),patch.object(m,'identify'),patch.object(m,'block',mock_read):
            m.LEGACY.mkdir()
            (m.LEGACY/'70000.part').write_bytes(data[0x70000:])
            (m.LEGACY/'00000.part').write_bytes(data[:11808])
            progress=[]
            result=m.read('Full',threading.Event(),lambda *args:progress.append(args),lambda _:None)
            self.assertEqual(m.load(result)[0],data)
            self.assertEqual(progress[-1][1],516096)
            self.assertEqual(sum(p[3] for p in progress),516096-77344)
