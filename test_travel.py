import unittest
from unittest.mock import patch, Mock
import e46

class Travel(unittest.TestCase):
    def run_rear(self, final, op='open', key='rear_driver'):
        def reply(bits):
            return bytes(3)+sum(1<<i for i in bits).to_bytes(29,'little')+bytes(1)
        moving=reply([32,65] if op=='open' else [33,66])
        if key=="rear_passenger":moving=reply([35,67])
        frames=iter([reply([]),moving,moving,reply(final),reply(final)])
        def request(s,data,*args):
            return next(frames) if data[0]==11 else b'ok'
        with patch.object(e46,'body_request',request), patch.object(e46,'release_switch') as release, patch.object(e46.time,'sleep'), patch.object(e46.time,'monotonic',side_effect=[0,.3,8.1]):
            try:
                return e46.window_travel(None,key,op,print,Mock(is_set=lambda:True))
            finally:
                release.assert_called_once()
    def test_release(self):
        self.assertTrue(self.run_rear([]))
        for bits in ([65],[32],[126]):
            with self.assertRaises(RuntimeError):self.run_rear(bits)
        with self.assertRaises(RuntimeError):self.run_rear([], 'close')

    def test_driver_stopped_without_closed_bit(self):
        frames=iter(bytes(3)+(1<<bit if bit else 0).to_bytes(29,'little')+bytes(1)
                    for bit in (0,83,0,0))
        def request(s,data,*args):
            return next(frames) if data[0]==11 else b'ok'
        with patch.object(e46,'body_request',request), patch.object(e46,'release_switch') as release, patch.object(e46.time,'sleep'):
            self.assertIsNone(e46.window_travel(None,'driver','close',print,Mock(is_set=lambda:True)))
            release.assert_called_once()

    def test_rear_passenger_release(self):
        self.assertIsNone(self.run_rear([], 'close','rear_passenger'))
        for bit in [67,68,34,35]:
            with self.assertRaises(RuntimeError):
                self.run_rear([bit],'close','rear_passenger')
