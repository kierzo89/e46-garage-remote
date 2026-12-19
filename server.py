import ipaddress
import json
import os
from pathlib import Path
import secrets
import signal
import ssl
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import e46

ROOT = Path(__file__).resolve().parent
PRIVATE = ROOT / '.private'
PORT = 8443
READ = {'test','scan','body','shd','doors:status','voltage'}
MOVE = {f'{key}:{op}' for key in [*e46.PANES,'roof','all','everything'] for op in ('open','close')}
LIGHT = {mode+name for mode in ('preview:','lamp:') for name in [*e46.LAMPS,'Demo']}
ALLOWED = set(e46.WINDSCREEN) | READ | MOVE | LIGHT | {'toot','doors:lock','doors:unlock'}
lock = threading.RLock()
current = None
closing = threading.Event()
status = dict(action='', result='Ready', log=[], voltage='— V', sampled='', lamp='')


last_attempt = last_sample = watch_until = next_toot = 0
supply = None
failed = False

def record_supply(value):
    global supply, last_sample, failed
    with lock:
        failed = value is None
        if not failed:
            supply = value
            last_sample = time.monotonic()
            status.update(voltage=f'{value:.1f} V',sampled=time.strftime('%H:%M:%S'))

def battery_state(now, connected):
    if not connected or failed or supply is None:
        return 'unavailable'
    if now-last_sample>25:return 'stale'
    if supply<=12.0:return 'critical'
    if supply<=12.2:return 'low'
    if supply>=15.0:return 'high'
    if supply>=13.2:return 'charging'
    return 'unknown'

def monitor_lamps(port):
    global last_attempt
    now=time.monotonic()
    if now<watch_until and now-last_attempt>=10:
        last_attempt=now
        try:
            record_supply(e46.read_supply(port,lambda _:None))
        except Exception:
            record_supply(None)
            raise

def adapter():
    paths = e46.detect()
    if len(paths) != 1:
        return None, 'Connect one HX cable'
    if not os.access(paths[0], 6):
        return None, 'USB access needed'
    return paths[0], 'HX connected'


def log(line):
    with lock:
        status['log'].append(str(line))
        del status['log'][:-400]


def show(name, index, total, on):
    with lock:
        status['lamp'] = f'{index}/{total} · {name}' if on else ''


class Job:
    def __init__(self, action, path, minutes):
        self.action, self.path, self.minutes = action, path, minutes
        self.id = secrets.token_hex(16)
        self.cancel = threading.Event()
        self.quiet = False
        self.started = threading.Event()
        self.until = time.monotonic()+1.5

    def is_set(self):
        # The original body routines expect a positive "still held" flag.
        if time.monotonic() >= self.until:
            self.cancel.set()
        return not self.cancel.is_set()

    def execute(self):
        if self.action in ('scan','test'):
            return e46.run(self.path, self.action=='scan', log)
        if self.action in LIGHT:
            mode, name = self.action.split(':')
            if mode=='lamp' and name!='Demo':
                return e46.light_cycle(self.path,name,self.cancel,show,log,latched=True,monitor=monitor_lamps)
            deadline = time.monotonic()+60*self.minutes if self.minutes else None
            return e46.light_test(self.path,name,self.cancel,show,log,mode=='preview',deadline)
        value = e46.windows(self.path,self.action,(lambda _:None) if self.quiet else log,self if self.action not in READ else None)
        if self.action=='voltage':
            record_supply(value)
            return status['voltage']
        return value

    def work(self):
        global current
        try:
            # Require a round trip from the initiating tab before any output.
            if self.action not in READ and (not self.started.wait(1.5) or not self.is_set()):
                result = ('Cancelled before start • Stop requested' if self.started.is_set()
                          else 'Cancelled before start • No browser heartbeat received')
            else:
                result = self.execute()
        except Exception as exc:
            if self.action=='voltage':record_supply(None)
            result = str(exc) or type(exc).__name__
        with lock:
            if not self.quiet:status.update(result=result,action='',lamp='')
            current = None


def command(data):
    global current, last_attempt, watch_until, next_toot
    op = data.get('op')
    with lock:
        if op=='state':
            path,note=adapter()
            now=time.monotonic()
            if data.get('watch') is True:
                watch_until=now+4
                if path and not current and not closing.is_set() and now-last_attempt>=10:
                    last_attempt=now
                    current=Job('voltage',path,0)
                    current.quiet=True
                    threading.Thread(target=current.work,daemon=False).start()
            return 200, dict(status, cable=note, battery=battery_state(now,bool(path)),
                             reading=bool(current and current.quiet), busy=bool(current),
                             stoppable=bool(current and current.action not in READ))
        if op=='lamp-off':
            if current and current.action.startswith('lamp:') and current.action==data.get('action'):
                current.cancel.set()
                current.started.set()
            return 200, {}
        if op=='stop':
            if current and current.action not in READ:
                current.cancel.set()
                current.started.set()
            return 200, {}
        if op=='pulse':
            if not current or data.get('id')!=current.id or not current.is_set():
                return 409, {'error':'Inactive'}
            current.until = time.monotonic()+1.5
            current.started.set()
            return 200, {}
        action, minutes = data.get('action'), data.get('minutes',0)
        if (op!='start' or not isinstance(action,str) or action not in ALLOWED or
            type(minutes)!=int or not 0<=minutes<=60 or (minutes and not action.endswith(':Demo'))):
            return 400, {'error':'Invalid command'}
        if current or closing.is_set():
            return 409, {'error':'Server busy'}
        path, note = adapter()
        if not path and not action.startswith('preview:'):
            return 409, {'error':note}
        if action=='voltage':last_attempt=time.monotonic()
        if action=='toot':
            if time.monotonic()<next_toot:
                return 429, {'error':'Wait five seconds between toots'}
            next_toot=time.monotonic()+5
        job = Job(action,path,minutes)
        status.update(action=action,result='Working…',log=[],lamp='')
        current = job
        threading.Thread(target=job.work,daemon=False).start()
        return 200, {'id':job.id if action not in READ else None}


class Handler(BaseHTTPRequestHandler):
    def log_message(self,*args):
        pass

    def reply(self,code,data,mime='application/json'):
        body = data if isinstance(data,bytes) else json.dumps(data).encode()
        self.send_response(code)
        self.send_header('Content-Type',mime)
        self.send_header('Content-Length',str(len(body)))
        self.send_header('Cache-Control','no-store')
        self.send_header('X-Content-Type-Options','nosniff')
        self.send_header('Content-Security-Policy',"default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        files = {'/factory.png':('bench/factory.png','image/png'),'/wiring.png':('bench/wiring.png','image/png'),'/bench':('bench/index.html','text/html; charset=utf-8'),'/bench.js':('bench/ui.js','text/javascript'),'/bench-main.py':('bench/main.py','text/plain'),'/':('index.html','text/html; charset=utf-8'),'/ui.js':('ui.js','text/javascript'),'/ui.css':('ui.css','text/css')}
        if self.path not in files:
            return self.reply(404,{})
        name,mime = files[self.path]
        self.reply(200,(ROOT/name).read_bytes(),mime)

    def do_POST(self):
        try:
            size = int(self.headers.get('Content-Length','0'))
            if not 0<size<=1024:
                raise ValueError
            raw = self.rfile.read(size)
        except ValueError:
            return self.reply(400,{})
        if (self.path!='/api' or self.headers.get('Host')!=self.server.host or
            self.headers.get('Origin')!='https://'+self.server.host):
            return self.reply(403,{'error':'Invalid request origin'})
        try:
            data = json.loads(raw)
            if not isinstance(data,dict):
                raise ValueError
        except (ValueError,RecursionError):
            return self.reply(400,{})
        self.reply(*command(data))


class Server(ThreadingHTTPServer):
    def verify_request(self,request,address):
        return ipaddress.ip_address(address[0]) in self.network

    def process_request_thread(self,request,address):
        request.settimeout(5)
        try:
            with self.context.wrap_socket(request,server_side=True) as tls:
                self.finish_request(tls,address)
        except OSError:
            pass
        finally:
            request.close()

    def service_actions(self):
        with lock:
            if current and current.action not in READ:
                current.is_set()


def wifi_address():
    try:
        uuid = subprocess.check_output(
            ['/usr/bin/nmcli','-g','GENERAL.CON-UUID','dev','show','wld0'],
            text=True, timeout=3, stderr=subprocess.DEVNULL).strip()
        if not uuid or uuid != os.environ.get('E46_WIFI_UUID'):
            return None
        info = json.loads(subprocess.check_output(
            ['/usr/sbin/ip','-j','-4','addr','show','dev','wld0'], timeout=3))
        addr = next(a for a in info[0]['addr_info'] if a['scope']=='global')
        return ipaddress.ip_interface(f"{addr['local']}/{addr['prefixlen']}")
    except (OSError, subprocess.SubprocessError, StopIteration, IndexError, ValueError):
        return None


def main():
    os.umask(0o077)
    PRIVATE.mkdir(exist_ok=True,mode=0o700)
    interface = wifi_address()
    while interface is None:
        time.sleep(3)
        interface = wifi_address()
    ip = str(interface.ip)
    if not any(interface.network.subnet_of(ipaddress.ip_network(n)) for n in ('10.0.0.0/8','172.16.0.0/12','192.168.0.0/16')):
        raise SystemExit('Private LAN required')
    key,cert = PRIVATE/'key.pem', PRIVATE/f'{ip}.pem'
    if not cert.exists() or subprocess.call(['openssl','x509','-in',cert,'-checkend','86400','-noout']):
        subprocess.run(['openssl','req','-x509','-newkey','ec','-pkeyopt','ec_paramgen_curve:P-256',
                        '-nodes','-keyout',key,'-out',cert,'-days','180','-subj','/CN=E46 LAN',
                        '-addext','subjectAltName=IP:'+ip],check=True)
        for old in PRIVATE.glob('*.*.*.*.pem'):
            if old!=cert:
                old.unlink()
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert,key)
    with Server((ip,PORT),Handler) as server:
        server.context, server.network = ctx, interface.network
        server.host = f'{ip}:{PORT}'
        fingerprint = subprocess.check_output(['openssl','x509','-in',cert,'-noout','-sha256','-fingerprint'],text=True)
        (PRIVATE/'access.txt').write_text(f'https://{server.host}\n{fingerprint}')
        def stop(*_):
            closing.set()
            threading.Thread(target=server.shutdown).start()
        signal.signal(signal.SIGTERM,stop)
        signal.signal(signal.SIGINT,stop)
        def monitor_wifi():
            while not closing.wait(3):
                if wifi_address() != interface:
                    stop()
                    return
        threading.Thread(target=monitor_wifi,daemon=True).start()
        server.serve_forever(poll_interval=.1)
        command({'op':'stop'})


if __name__=='__main__':
    main()
