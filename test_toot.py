import unittest
from unittest.mock import Mock,patch
import e46

class Toot(unittest.TestCase):
    def setUp(self):
        self.port=Mock()
        self.held=Mock(is_set=lambda:True)
        self.port.read_all.return_value=bytes.fromhex('00 06 0c 4d 01 46 00 04 a0 a4 00 06 0c 4d 00 47 00 04 a0 a4')
        self.state=patch.object(e46,'lock_status',return_value=('Unlocked',bytes(29))).start()
        self.addCleanup(patch.stopall)

    @patch('e46.time.sleep')
    def test_pulse(self,sleep):
        self.assertIn('output off',e46.toot(self.port,Mock(),self.held))
        self.assertEqual([c.args[0][4] for c in self.port.write.call_args_list],[1,0])
        self.assertAlmostEqual(sleep.call_args_list[1].args[0],.1,delta=.01)

    def test_interlocks(self):
        for state,bit in [('Locked',0),('Unlocked',77),('Unlocked',78),('Unlocked',89)]:
            self.state.return_value=state,(1<<bit).to_bytes(29,'little')
            with self.assertRaises(RuntimeError):e46.toot(self.port,Mock(),self.held)
        self.port.write.assert_not_called()

    @patch('e46.time.sleep')
    def test_release_on_failure(self,sleep):
        self.port.write.side_effect=[OSError(),6]
        with self.assertRaises(OSError):e46.toot(self.port,Mock(),self.held)
        self.assertEqual(self.port.write.call_args.args[0][4],0)

    def door(self,action,before,after,bit=None):
        readings=iter([(before,bytes(29))])
        self.state.side_effect=lambda *_:next(readings,(after,bytes(29) if bit is None else (1<<bit).to_bytes(29,'little')))
        with patch.object(e46.serial,'Serial') as serial, patch.object(e46,'body_request',return_value=e46.GM_ID),patch.object(e46,'switch_pulse',return_value=True),patch.object(e46.time,'sleep'):
            serial.return_value.__enter__.return_value=self.port
            return e46.windows('fake','doors:'+action,Mock(),self.held)

    def test_lock_once(self):
        self.assertIn('Locked • 1 chirp',self.door('lock','Unlocked','Locked'))
        self.assertEqual([c.args[0][4] for c in self.port.write.call_args_list],[1,0])

    def test_unlock_twice(self):
        self.assertIn('Unlocked • 2 chirps',self.door('unlock','Locked','Unlocked'))
        self.assertEqual([c.args[0][4] for c in self.port.write.call_args_list],[1,0,1,0])

    def test_no_false_chirps(self):
        self.door('lock','Locked','Locked')
        self.door('unlock','Locked','Locked')
        self.door('lock','Unlocked','Secured')
        self.door('lock','Unlocked','Locked',89)
        self.held.is_set=lambda:False
        self.door('unlock','Locked','Unlocked')
        self.port.write.assert_not_called()

    def test_no_second_on_bad_reply(self):
        self.port.read_all.return_value=b''
        self.assertIn('incomplete',self.door('unlock','Locked','Unlocked'))
        self.assertEqual(self.port.write.call_count,2)
