import unittest
import ms43_profile
import ms43_store as store

@unittest.skipUnless((store.LIB/'MS43-7545150-430066-calibration-only.bin').is_file(), 'Private calibration fixture required')
class Profile(unittest.TestCase):
    def test_saved_calibration(self):
        data = (store.LIB/'MS43-7545150-430066-calibration-only.bin').read_bytes()
        self.assertIn('BF11',ms43_profile.check(data))
        for offset in (8,32,128,16352,16354,16358):
            changed = bytearray(data)
            changed[offset] ^= 1
            with self.assertRaises(ValueError):
                ms43_profile.check(changed)

class Coverage(unittest.TestCase):
    def test_exclusions(self):
        from ms43_offline import coverage
        self.assertEqual(coverage(bytes(65536))['total_excluded'],17)
        full=coverage(b'\xff'*524288)
        self.assertEqual(full['total_excluded'],65536+16+17)
        self.assertEqual([s['non_ff_tail_bytes'] for s in full['sections']],[0,0])
        with self.assertRaises(ValueError):
            coverage(b'')
