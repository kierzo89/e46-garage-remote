import time
import unittest
from unittest.mock import patch
import server


class Remote(unittest.TestCase):
    def send(self,op,**kwargs):
        code,data=server.command(dict(op=op,**kwargs))
        self.assertEqual(code,200)
        return data

    def finish(self):
        for _ in range(200):
            state=self.send('state')
            if not state['busy']:
                return state
            time.sleep(.01)
        self.fail('Worker still running')

    @patch('server.adapter',return_value=('fake','connected'))
    @patch('e46.windows')
    def test_controls(self,windows,adapter):
        windows.return_value=12.4
        self.send('start',action='voltage')
        self.assertIn('12.4 V',self.finish()['voltage'])
        windows.reset_mock()
        self.send('start',action='doors:unlock')
        self.send('stop')
        self.finish()
        windows.assert_not_called()
        def simulate(path,action,log,held):
            self.assertEqual(action,'driver:close')
            while held.is_set():
                time.sleep(.01)
            return 'Stopped'
        windows.side_effect=simulate
        job=self.send('start',action='driver:close')
        self.send('pulse',**job)
        time.sleep(.1)
        self.send('stop')
        self.assertEqual(self.finish()['result'],'Stopped')
        windows.assert_called_once()
        self.assertEqual(server.command(dict(op='pulse',**job))[0],409)

    def test_battery(self):
        for v,state in [(12,'critical'),(12.2,'low'),(12.3,'unknown'),(13.1,'unknown'),(13.2,'charging'),(14.9,'charging'),(15,'high')]:
            server.record_supply(v)
            self.assertEqual(server.battery_state(time.monotonic(),True),state)
        self.assertEqual(server.battery_state(time.monotonic()+26,True),'stale')
        self.assertEqual(server.battery_state(time.monotonic(),False),'unavailable')
        server.record_supply(None)
        self.assertEqual(server.battery_state(time.monotonic(),True),'unavailable')

    @patch('server.adapter',return_value=('fake','connected'))
    @patch('e46.windows',return_value=13.6)
    def test_shared_watch(self,windows,adapter):
        server.last_attempt=0
        before=self.send('state')['result']
        self.send('state',watch=True)
        self.finish()
        s=self.send('state',watch=True)
        self.assertEqual(s['battery'],'charging')
        self.assertEqual(s['result'],before)
        windows.assert_called_once()
