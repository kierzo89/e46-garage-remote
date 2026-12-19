import unittest
from unittest.mock import patch,Mock
import e46

class Lamps(unittest.TestCase):
    def simulate(self, idle, actual, selection='Parking lights'):
        self.outputs=[]
        def request(port,data,log,address,*args):
            if data==b'\0':
                return e46.LSZ_ID if address else e46.GM_ID
            if data==b'\x0b':
                return bytes(3)+bytes.fromhex('10 40 '+idle)+(actual if len(self.outputs)==1 else bytes(3))+bytes(26)
            self.outputs.append(data[5:8])
            return b'ok'
        cancel=Mock(is_set=lambda:False,wait=lambda delay:False)
        with patch.object(e46.serial,'Serial'), patch.object(e46,'body_request',request):
            e46.light_test('test',selection,cancel,Mock(),Mock())

    def test_idle(self):
        for idle in ('fe fe','ff ff'):
            self.simulate(idle,bytes.fromhex('02 48 08'))
            self.assertEqual(self.outputs,[bytes.fromhex('02 48 08'),bytes(3)])
    def test_switch(self):
        with self.assertRaisesRegex(RuntimeError,'switches active'):
            self.simulate('40 fe',bytes(3))
        self.assertEqual(self.outputs,[])
    def test_mismatch(self):
        with self.assertRaisesRegex(RuntimeError,'not confirmed'):
            self.simulate('fe fe',bytes(3))
        self.assertEqual(self.outputs[-1],bytes(3))

    def test_low_beams(self):
        self.simulate('fe fe',bytes.fromhex('00 30 00'),'Low beams')
        self.assertEqual(self.outputs,[bytes.fromhex('00 06 00'),bytes(3)])

    def test_switch_until_off(self):
        from threading import Event
        cancel=Event()
        commands=[]
        def request(port,data,log,address,*args):
            if data==b'\0':
                return e46.LSZ_ID if address else e46.GM_ID
            if data==b'\x0b':
                bits=bytes.fromhex('00 30 00') if len(commands)==1 else bytes(3)
                return bytes(3)+bytes.fromhex('10 40 fe fe')+bits+bytes(26)
            commands.append(data[5:8])
            return b'ok'
        waits=[]
        def wait(delay):
            waits.append(delay)
            if len(waits)>=15:cancel.set()
            return cancel.is_set()
        cancel.wait=wait
        with patch.object(e46.serial,'Serial'), patch.object(e46,'body_request',request):
            e46.light_cycle('test','Low beams',cancel,Mock(),Mock(),latched=True)
        self.assertGreater(sum(waits),10)
        self.assertEqual(commands,[bytes.fromhex('00 06 00'),bytes(3)])
