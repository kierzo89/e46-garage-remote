"""Smoke test against an idle server. Uses only cable-free preview."""
import http.client
import json
from pathlib import Path
import ssl
import time
from urllib.parse import urlsplit

folder = Path(__file__).resolve().parent/'.private'
url, _ = (folder/'access.txt').read_text().splitlines()
host = urlsplit(url)
context = ssl.create_default_context(cafile=folder/(host.hostname+'.pem'))
def send(op,origin=url,expected=200,**kw):
    conn = http.client.HTTPSConnection(host.netloc,context=context,timeout=4)
    conn.request('POST','/api',json.dumps(dict(op=op,**kw)),{'Origin':origin})
    res = conn.getresponse()
    data = json.load(res)
    assert res.status==expected,(res.status,data)
    return data
for page in ['/','/ui.js','/ui.css']:
    conn=http.client.HTTPSConnection(host.netloc,context=context,timeout=4)
    conn.request('GET',page)
    res=conn.getresponse()
    assert res.status==200 and len(res.read())>1000
send('state',origin='https://example.com',expected=403)
send('start',action='invalid',expected=400)
s=send('state')
print(s['cable'])
assert not s['busy']
job=send('start',action='preview:Low beams')
send('pulse',**job)
time.sleep(.15)
assert 'Low beams' in send('state')['lamp']
send('start',action='preview:Demo',expected=409)
time.sleep(2)
s=send('state')
assert not s['busy'] and 'Stopped' in s['result'],s['result']
print('HTTPS, assets, code-free access, origin, allowlist, preview, busy and heartbeat timeout passed')
