from unittest import TestCase,mock
from pathlib import Path
import tempfile,threading,json,struct
import ms43_store as m
import ms43_offline as offline

class Files(TestCase):
    def setUp(self):
        tmp=tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(mock.patch.stopall)
        source=m.LIB/'MS43-7545150-430066-calibration-only.bin'
        if not source.is_file(): self.skipTest("Private calibration fixture required")
        self.cal=source.read_bytes()
        mock.patch.object(m,'LIB',Path(tmp.name)).start()
        mock.patch.object(m,'connect',side_effect=AssertionError('No hardware access')).start()
        self.path=m.LIB/source.name
        self.path.write_bytes(self.cal)
        self.record=self.path.with_suffix('.sha256')
        self.record.write_text(offline.ORIGINAL+'  '+self.path.name)
        self.cancel=threading.Event()
        self.progress=mock.Mock()
    def go(self,restore=False,path=None):
        return offline.run(path or self.path,self.cancel,self.progress,lambda _:None,restore)
    def test_rehearsal(self):
        folder=self.go()
        r=json.loads((folder/'report.json').read_text())
        self.assertEqual(r['bytes_compared'],65536)
        self.assertFalse(r['ecu_written'])
        self.assertEqual(list(folder.glob('*.bin')),[])
        self.assertEqual(self.progress.call_args.args[1],131072)
    def test_manifest(self):
        for text in ('', 'bad', offline.ORIGINAL+'  wrong.bin'):
            self.record.write_text(text)
            with self.assertRaises(ValueError):self.go()
        self.record.unlink()
        with self.assertRaises(ValueError):self.go()
    def test_cancel(self):
        self.cancel.set()
        with self.assertRaises(InterruptedError):self.go()
        self.assertEqual(list((m.LIB/'Offline').iterdir()),[])
    def test_changed_source(self):
        self.progress.side_effect=lambda *_:self.path.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError,'changed'):self.go()
    def test_wrong_size(self):
        with self.assertRaisesRegex(ValueError,'512'):self.go(True)
    def test_synthetic_full(self):
        data=bytearray(524288)
        data[0xe000:0x10000]=b'\xff'*8192
        data[0x70000:]=self.cal
        data[0x6ffba:0x6ffc0]=b'430066'
        data[100:200]=data[66000:66100]=bytes(range(100))
        struct.pack_into('<I',data,453978,458764)
        struct.pack_into('<HII',data,458210,1,0x90000,0x9001f)
        for table in (458174,458190):
            struct.pack_into('<IIII',data,table,2,8,10,12)
        data[458168:458172]=data[471036:471040]
        full=m.save(data,'test')
        out=self.go(True,full)
        self.assertEqual((out/'restored.bin').read_bytes(),data)
        data[458158]^=1
        with self.assertRaisesRegex(ValueError,'monitor checksum'):self.go(True,m.save(data,'test'))
