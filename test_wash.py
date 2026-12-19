import unittest
from unittest.mock import patch,Mock
import e46

class Windscreen(unittest.TestCase):
    def simulate(self,action,active=(),error=False,cancel=False):
        self.calls=[]
        now=[0]
        held=Mock(is_set=lambda:not cancel or not self.calls)
        def request(port,data,*args):
            if data[0]==12:
                self.calls.append(data)
                if error and data[-1]:raise RuntimeError('Lost reply')
                return b'ok'
            bits=active if not self.calls else ([43,73] if len(self.calls)==1 else [])
            return bytes(3)+sum(1<<bit for bit in bits).to_bytes(29,'little')+bytes(1)
        with patch.object(e46,'body_request',request),patch.object(e46.time,'monotonic',lambda:now[0]),patch.object(e46.time,'sleep',lambda delay:now.__setitem__(0,now[0]+delay)):
            self.result=e46.windscreen(None,action,Mock(),held)
        return now[0]

    def test_timers(self):
        for action,cell,duration in [('screen:wash',42,.5),('screen:wipe',43,10)]:
            self.assertAlmostEqual(self.simulate(action),duration,delta=.06)
            self.assertEqual(self.calls,[bytes([12,cell,i]) for i in (1,0)])
    def test_busy(self):
        for bit in [14,42,43,73,74,98]:
            with self.assertRaises(RuntimeError):self.simulate('screen:wipe',[bit])
            self.assertFalse(self.calls)
    def test_stop_and_error(self):
        for action in e46.WINDSCREEN:
            self.assertEqual(self.simulate(action,cancel=True),0)
            self.assertEqual(self.calls[-1][-1],0)
            with self.assertRaises(RuntimeError):self.simulate(action,error=True)
            self.assertEqual(self.calls[-1][-1],0)
