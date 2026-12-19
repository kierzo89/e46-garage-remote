#!/usr/bin/python3
"""E46 OBD-II scanner for raw K-line adapters. Requires pyserial."""
import os, sys, glob, time, argparse, subprocess, threading
from pathlib import Path
import serial

def detect():
    return sorted(glob.glob('/dev/serial/by-id/usb-HX_D-CAN_*-if*'))

def packet(data):
    return data + bytes([sum(data) & 255])

def code(a,b):
    return 'PCBU'[a>>6] + f'{a&63:02X}{b:02X}'

def frames(raw,kwp):
    """Strict framing. Never silently interpret truncated traffic as zero faults."""
    while raw:
        if len(raw)<5:
            raise ValueError('Incomplete response')
        if kwp:
            if raw[0]&0xc0 != 0x80 or raw[1]!=0xf1:
                raise ValueError('Unexpected KWP header')
            n=raw[0]&63
            start=3 if n else 4
            end=start+(n or raw[3])+1
        else:
            if raw[:2]!=b'\x48\x6b':
                raise ValueError('Unexpected ISO header')
            start=3
            end={0x7f:7,0x41:10,0x43:11,0x47:11,0x49:11}.get(raw[3])
            if not end:raise ValueError("Unexpected ISO service")
        msg,raw=raw[:end],raw[end:]
        if len(msg)!=end or packet(msg[:-1])!=msg or end<=start+1:
            raise ValueError('Incomplete frame or checksum mismatch')
        yield msg[2],msg[start:-1]

def pause_until(t):
    time.sleep(max(0,t-time.monotonic()))

class Scanner:
    def __init__(self,port,log):
        self.s,self.log=port,log
        self.kwp=False

    def receive(self,limit=.65):
        data=bytearray()
        stop=time.monotonic()+limit
        idle=stop
        while time.monotonic()<min(stop,idle):
            part=self.s.read(self.s.in_waiting or 1)
            if part:
                data.extend(part)
                idle=time.monotonic()+.15
        if data:self.log('RX  '+data.hex(' ').upper())
        return bytes(data)

    def exchange(self,body,fast=False):
        req=packet(body)
        if not fast:
            time.sleep(.065)
            self.s.reset_input_buffer()
        if fast:
            self.s.write(req)
        else:
            for b in req:
                self.s.write(bytes([b]))
                time.sleep(.006)
        self.log('TX  '+req.hex(' ').upper())
        data=self.receive(1.6)
        if data.startswith(req):
            data=data[len(req):]
            if not data:self.log('Cable echo only')
        return list(frames(data,self.kwp))

    def wake(self,fast):
        s=self.s
        self.log('Trying KWP fast start…' if fast else 'Trying 5-baud start…')
        time.sleep(.45)
        s.reset_input_buffer()
        t=time.monotonic()
        try:
            if fast:
                s.break_condition=True
                pause_until(t+.025)
                s.break_condition=False
                pause_until(t+.05)
            else:
                # 0x33, start bit, eight bits LSB first, stop bit
                for i,bit in enumerate([0,1,1,0,0,1,1,0,0,1]):
                    s.break_condition=not bit
                    pause_until(t+.2*(i+1))
        finally:
            if s.break_condition:s.break_condition=False
        if fast:
            self.kwp=True
            s.reset_input_buffer()
            return any(len(p)==3 and p[0]==0xc1 for _,p in self.exchange(bytes.fromhex('c1 33 f1 81'),True))
        buf=bytearray()
        until=time.monotonic()+.65
        while time.monotonic()<until:
            buf.extend(s.read(1))
            if len(buf)>=3 and buf[-3]==85:
                break
        self.log('Wake reply  '+(buf.hex(' ').upper() or 'none'))
        if len(buf)<3 or buf[-3]!=85:return False
        keys=buf[-2:]
        self.kwp=keys[0]==143
        if not self.kwp and keys not in (b'\x08\x08',b'\x94\x94'):return False
        time.sleep(.03)
        s.write(bytes([keys[1]^255]))
        return self.receive().endswith(b'\xcc')

    def ask(self,data):
        head=bytes([192+len(data),51,241]) if self.kwp else bytes.fromhex('68 6a f1')
        return self.exchange(head+data)

    def run(self,scan):
        for fast in (False,True):
            try:
                if not self.wake(fast):continue
                replies=self.ask(bytes([1,0]))
                ids={a for a,p in replies if len(p)==6 and p[:2]==bytes([65,0])}
                if ids:break
                self.log('No valid supported-PID reply')
            except ValueError as e:self.log(str(e))
        else:
            raise RuntimeError('No verified ECU reply. Check K mode, ignition position II and the OBD plug. USB timing or unsupported OBD protocols can also cause this.')
        self.log('Connected via '+('ISO 14230 (KWP)' if self.kwp else 'ISO 9141-2')+' • ECU '+', '.join(f'{a:02X}' for a in sorted(ids)))
        if not scan:return 'Connection verified'
        counts={}
        try:
            for a,p in self.ask(bytes([1,1])):
                if len(p)==6 and p[:2]==bytes([65,1]):
                    counts[a]=p[2]&127
                    self.log(f'ECU {a:02X} • MIL {"on" if p[2]&128 else "off"} • {counts[a]} stored')
        except ValueError as e:self.log(str(e))
        partial=False
        total=0
        for mode,name in [(3,'Stored'),(7,'Pending')]:
            self.log('\n'+name+' emissions codes')
            found={}
            try:
                for a,p in self.ask(bytes([mode])):
                    if len(p)<3 or len(p)%2!=1 or p[0]!=64+mode:
                        self.log(f'ECU {a:02X} • unexpected or negative reply {p.hex(" ")}')
                        partial=True
                        continue
                    codes=found.setdefault(a,set())
                    codes.update(code(x,y) for x,y in zip(p[1::2],p[2::2]) if x or y)
            except ValueError as e:
                self.log(str(e))
                partial=True
            for a in sorted(ids|found.keys()|counts.keys()):
                if a not in found:
                    self.log(f'ECU {a:02X} • no valid reply, status unknown')
                    partial=True
                    continue
                result=found[a]
                total+=len(result)
                self.log(f'ECU {a:02X} • '+(', '.join(sorted(result)) or 'No codes returned'))
                if mode==3 and counts.get(a,len(result))!=len(result):
                    self.log('Stored count mismatch • result incomplete')
                    partial=True
        return ('Partial scan' if partial else 'Scan finished')+f' • {total} code entries received'

def run(path,scan,log):
    if not path:raise RuntimeError('HX D-CAN cable not detected. Reconnect USB and retry.')
    log(f'{path} → {os.path.realpath(path)}')
    if not os.access(path,os.R_OK|os.W_OK):
        raise RuntimeError('Serial access unavailable. Check permissions and USB connection.')
    with serial.Serial(path,10400,timeout=.005,write_timeout=.4,exclusive=True) as s:
        log('Serial port open • 10400 baud')
        return Scanner(s,log).run(scan)

def body_request(s,data,log,address=0,held=None):
    from functools import reduce
    from operator import xor
    req=bytes([address,len(data)+3])+data
    req+=bytes([reduce(xor,req)])
    time.sleep(.15)
    s.reset_input_buffer()
    if held is not None and not held.is_set():return None
    s.write(req)
    # Finish when the declared DS2 frame arrives instead of waiting for 128 bytes.
    def frame():
        head=s.read(2)
        if len(head)!=2 or head[1]<4:return head
        return head+s.read(head[1]-2)
    reply=frame()
    if reply==req:reply+=frame()
    log('TX  '+req.hex(' ')+'   RX  '+reply.hex(' '))
    reply=reply.removeprefix(req)
    if not reply:raise RuntimeError('No module reply after removing cable echo')
    if len(reply)<4 or reply[0]!=address or reply[1]!=len(reply) or reduce(xor,reply):
        raise RuntimeError('Incomplete or corrupt module reply')
    if reply[2]!=160:raise RuntimeError(f'Module {address:02X} declined request • status {reply[2:].hex(" ")}')
    return reply

def switch_pulse(port,addr,cell,log,held=None):
    """Use only switch inputs. Release even on an invalid acknowledgement."""
    if (addr,cell) not in {(8,4),(8,2),(0,52),(0,53)}:
        raise ValueError('Not a supported switch')
    sent=True
    try:
        sent=body_request(port,bytes((12,cell,1)),log,addr,held) is not None
        return sent
    finally:
        if sent:
            release_switch(port,addr,cell,log)

def release_switch(port,addr,cell,log):
    try:
        body_request(port,bytes((12,cell,0)),log,addr)
    except Exception as exc:
        raise RuntimeError('Switch release unconfirmed. Check vehicle immediately.') from exc

def lock_status(port,log):
    data=body_request(port,b'\x0b\x00',log)[3:-1]
    if len(data)!=29:raise RuntimeError('Unexpected GM5 status length')
    state='Secured' if data[14]&128 else 'Locked' if data[14]&64 else 'Selectively unlocked' if data[15]&1 else 'Unlocked'
    log(f'GM5 • {state} • door contact mask {data[6]&15:01X}')
    return state,data

def roof_position(data):
    return int.from_bytes(data[5:7],'big')

def describe_roof(data):
    pos=roof_position(data)
    label='Closed range' if 0x8c2<=pos<=0x8c5 else 'Slide position' if pos>0x8c5 else 'Outside slide range'
    if pos==0xd87:label='Open reference'
    return f'{label} • {pos:04X}'

def travel(s,action,before,read,log,running):
    """One switch activation per click. Never restart after no movement."""
    opening=action=='roof:open'
    cell={'roof:open':4,'roof:close':2}[action]
    previous=roof_position(before)
    if running is None or not running.is_set():return 'Cancelled'
    if opening and previous==0xd87:return 'Already at open reference'
    if previous<0x8c2 or previous==0xffff:return 'Outside known slide range • use physical switch'
    if not opening and previous<=0x8c5:return 'Already in closed range'
    if before[0]&0x15 or before[3] or not before[2]&128:
        return 'Roof busy or uninitialized • use physical switch'
    s.timeout=.25
    reason='Travel time limit reached'
    sent=True
    try:
        sent=body_request(s,bytes([12,cell,1]),log,8,running) is not None
        if not sent:return 'Cancelled'
        deadline=time.monotonic()+15
        refreshed=time.monotonic()
        while running.is_set() and time.monotonic()<deadline:
            data=read()
            pos=roof_position(data)
            if not running.is_set():break
            if not data[2]&128 or data[0]&(0x05 if opening else 0x11):
                reason='Input changed'
                break
            change=(pos-previous)*(1 if opening else -1)
            if change<0 or pos==0xffff:
                reason='Unexpected position change'
                break
            if not opening and pos<=0x8c5:
                reason='Closing stopped'
                break
            if change==0:
                reason='Travel stopped • check position'
                break
            # SHD46 releases a diagnostic switch after about 2.7 s.
            # Renew only while the manual input and direction are both active.
            if time.monotonic()-refreshed>=1.4:
                if data[3]!=(0x10 if opening else 0x04):
                    reason='Module ended movement'
                    break
                if not body_request(s,bytes([12,cell,1]),log,8,running):break
                refreshed=time.monotonic()
            previous=pos
    finally:
        if sent:release_switch(s,8,cell,log)
    if not running.is_set():reason='Stopped'
    time.sleep(.35)
    final=read()
    if not opening and 0x8c2<=roof_position(final)<=0x8c5:
        return describe_roof(final)
    if opening and roof_position(final)==0xd87:return describe_roof(final)
    return reason+' • '+describe_roof(final)

# GM5 digital switch inputs, motor feedback (open/close), closed indicator.
# Keep the module in charge of motor outputs. Do not energise relays directly.
PANES={
    'driver':('Driver front',10,82,83,124),
    'passenger':('Passenger front',12,84,85,125),
    'rear_driver':('Driver rear',32,65,66,126),
    'rear_passenger':('Passenger rear',34,68,67,127)}
def flag(data,n):
    return bool(data[n//8] & (1<<(n%8)))

def window_travel(s,key,op,log,running):
    name,base,down,up,limit=PANES[key]
    opening=op=='open'
    switch=base+(0 if opening else 1)
    expected,opposite=(down,up) if opening else (up,down)
    def feedback():
        data=body_request(s,b'\x0b\x00',log)[3:-1]
        if len(data)!=29:raise RuntimeError('Invalid window status')
        return data
    current=feedback()
    # Passenger QFBZ stayed high during a confirmed physical open/close.
    reliable = key!='passenger'
    if reliable and not opening and flag(current,limit):
        log(name+' • already closed')
        return True
    if any(flag(current,i) for i in (down,up,base,base+1)):
        raise RuntimeError(name+' • window already active')
    log(name+' • '+('opening' if opening else 'closing'))
    active=False
    timed_out=False
    sent=True
    try:
        sent=body_request(s,bytes([12,switch,1]),log,0,running) is not None
        if not sent:return False
        start=renewed=time.monotonic()
        while running.is_set():
            data=feedback()
            now=time.monotonic()
            if flag(data,opposite) or (flag(data,base+int(opening)) and not flag(data,switch)):
                raise RuntimeError(name+' • opposite direction detected')
            if reliable and not opening and flag(data,limit):break
            if now-start>=8:
                timed_out=True
                break
            if not flag(data,expected):
                if active or now-start>=.65:break
                continue
            active=True
            if now-renewed>=1.4:
                if not body_request(s,bytes([12,switch,1]),log,0,running):break
                renewed=time.monotonic()
    finally:
        if sent:release_switch(s,0,switch,log)
    if not running.is_set():return False
    time.sleep(.25)
    final=feedback()
    if timed_out and (flag(final,expected) or (reliable and not opening and not flag(final,limit))):
        time.sleep(.4)
        final=feedback()
    # A rear motor may report active until the virtual switch is released.
    # Keep the drive limit and require stopped feedback before advancing.
    if timed_out and opening and active and not any(flag(final,i) for i in (up,down,base,base+1,limit)):
        log(name+' • stopped on release at travel limit, verify opening')
        return True
    if (timed_out and key=='rear_passenger' and not opening and active
            and not flag(final,limit)
            and not any(flag(final,i) for i in (up,down,base,base+1))):
        log(name+' • stopped after switch release at 8 s, visually verify closure')
        return None
    if timed_out and not (reliable and not opening and flag(final,limit)):
        raise RuntimeError(name+' • timed out, check glass')
    if flag(final,up) or flag(final,down):raise RuntimeError(name+' • still moving')
    if not opening and active and (not reliable or not flag(final,limit)):
        if flag(final,base) or flag(final,base+1):
            raise RuntimeError(name+' • switch still active')
        log(name+' • motor stopped, visually verify closure')
        return None  # Travel observed, position unverified.
    if not reliable:
        log(name+(' • motor stopped, check glass' if active else ' • no motor activity detected'))
        return active
    if flag(final,limit)==opening:
        raise RuntimeError(name+' • requested position not confirmed')
    log(name+(' • motor stopped, check opening' if opening else ' • closed flag set'))
    return active or not opening

def read_supply(s,log):
    # GM5 STATUS_ANALOG, KL30E supply, tenths of a volt.
    data=body_request(s,bytes([11,1]),log)[3:-1]
    if len(data)!=21 or data[0] in (0,255):
        raise RuntimeError('Invalid GM5 supply reading')
    return data[0]/10

# ZKE5_S12 switch inputs SW1 and SWA. Leave relay and pump control to GM5.
WINDSCREEN = {'screen:wipe': (43,10.0), 'screen:wash': (42,.5)}

def windscreen(port,action,log,held):
    cell,duration=WINDSCREEN[action]
    def read():
        data=body_request(port,b'\x0b\x00',log)[3:-1]
        if len(data)!=29:raise RuntimeError('Invalid GM5 wiper status')
        return data
    before=read()
    if any(flag(before,n) for n in (14,42,43,73,74,98)):
        raise RuntimeError('Wipers or washer active • check stalk and wait for blades to park')
    if held is None or not held.is_set():return 'Cancelled'
    wash=cell==42
    log('Screen wash requested' if wash else 'Front wipers requested')
    sent=True
    observed=False
    try:
        start=time.monotonic()
        sent=body_request(port,bytes((12,cell,1)),log,0,held) is not None
        if not sent:return 'Cancelled'
        while held.is_set() and time.monotonic()-start<duration:
            if wash:
                time.sleep(.025)
                continue
            state=read()
            if flag(state,14) or flag(state,42):break
            observed |= flag(state,73) or flag(state,74)
            if not flag(state,cell):break
            time.sleep(.05)
    finally:
        if sent:release_switch(port,0,cell,log)
    final=read()
    if flag(final,cell):
        raise RuntimeError('Stalk input still active • check vehicle immediately')
    if not held.is_set():return 'Stopped • check blade position'
    if wash:return 'Wash request released • check spray and blades'
    return ('Wiper activity detected' if observed else 'Wiper activity unconfirmed')+' • switch released'

def toot(port,log,held,*,expected='Unlocked'):
    state,data=lock_status(port,log)
    if state!=expected or any(flag(data,n) for n in (77,78,89)):
        raise RuntimeError('Chirp skipped • check lock and alarm status')
    # Fixed GM5 SIRENE pulse. Send release before waiting for either reply.
    on=bytes.fromhex('00 06 0c 4d 01 46')
    off=bytes.fromhex('00 06 0c 4d 00 47')
    ack=bytes.fromhex('00 04 a0 a4')
    time.sleep(.16)
    port.reset_input_buffer()
    if held is None or not held.is_set():return 'Cancelled'
    start=time.monotonic()
    try:
        port.write(on)
        time.sleep(max(0,start+.100-time.monotonic()))
    finally:
        port.write(off)
        port.flush()
    time.sleep(.18)
    replies=port.read_all()
    log('Siren pulse replies • '+replies.hex(' '))
    _,data=lock_status(port,log)
    if flag(data,77):
        release_switch(port,0,77,log)
        _,data=lock_status(port,log)
        if flag(data,77):raise RuntimeError('Siren still active • check car immediately')
    if replies not in (on+ack+off+ack,ack+ack):
        return 'Pulse acknowledgement incomplete • siren output now off'
    return 'Toot sent • siren output off'

def windows(path,action,log,held=None):
    with serial.Serial(path,9600,parity='E',timeout=.55,write_timeout=.4,exclusive=True) as s:
        ident=body_request(s,b'\x00',log)
        if ident!=bytes.fromhex('00 10 a0 83 45 46 07 32 06 46 13 43 18 01 45 49'):
            raise RuntimeError('Different body module detected. Body controls disabled.')
        if action=='toot':return toot(s,log,held)
        if action in WINDSCREEN:return windscreen(s,action,log,held)
        if action=='voltage':
            return read_supply(s,log)
        if action=='body':return 'Body module verified • no movement requested'
        if action=='shd' or action.startswith('roof:'):
            roof=body_request(s,bytes([0]),log,address=8)
            if len(roof)<8:raise RuntimeError('Missing sunroof identification')
            def read_roof():
                snapshot=body_request(s,b'\x0b',log,address=8)[3:-1]
                if len(snapshot)!=8:raise RuntimeError('Unrecognized sunroof data')
                log('SHD status • '+snapshot.hex(' ').upper())
                return snapshot
            before=read_roof()
            if action=='shd':return describe_roof(before)
            if roof.hex()!='0810a086928756b404047848032519c6':
                raise RuntimeError('Unexpected SHD identity')
            return travel(s,action,before,read_roof,log,held)
        if action.startswith('doors:'):
            state,data=lock_status(s,log)
            if action=='doors:status':return 'Central locking • '+state
            if action=='doors:lock':
                if data[6]&15:raise RuntimeError('Close all doors first')
                if state!='Unlocked':return 'No action • '+state
            elif state=='Unlocked':return 'Already unlocked'
            cell={'doors:lock':52,'doors:unlock':53}[action]
            if not switch_pulse(s,0,cell,log,held):return 'Cancelled'
            time.sleep(.65)
            actual,_=lock_status(s,log)
            result='Central locking • '+actual+(' (unchanged)' if state==actual else '')
            target,count=('Locked',1) if action=='doors:lock' else ('Unlocked',2)
            # Only web commands carry a heartbeat. The desktop remains silent.
            if held is None or actual!=target or actual==state:return result
            log(result)
            for _ in range(count):
                if not held.is_set():return result+' • chirps cancelled'
                try:
                    response=toot(s,log,held,expected=target)
                except Exception as exc:
                    return result+' • '+str(exc)
                if not response.startswith('Toot sent'):return result+' • '+response
            return result+(' • 1 chirp sent' if count==1 else ' • 2 chirps sent')
        group,op=action.split(':')
        if op not in ('open','close'):raise ValueError('Unknown window operation')
        if held is None or not held.is_set():return 'Cancelled'
        keys=tuple(PANES) if group in ('all','everything') else (group,)
        s.timeout=.3
        uncertain=[]
        verify=[]
        for key in keys:
            if not held.is_set():return 'Stopped'
            result=window_travel(s,key,op,log,held)
            if result is None:verify.append(PANES[key][0])
            elif not result:uncertain.append(PANES[key][0])
        if not held.is_set():return 'Stopped'
        summary='Check window openings' if op=='open' else 'Window closed flags confirmed'
        if verify:summary='Motor stopped • verify closure: '+', '.join(verify)
        if uncertain:summary='No motion detected • '+', '.join(uncertain)+(' • verify closure: '+', '.join(verify) if verify else '')
    if group=='everything' and held.is_set():
        log(summary)
        return summary+' • '+windows(path,'roof:'+op,log,held)
    return summary

def battery_label(voltage):
    # Interstate Batteries automotive open-circuit chart. GM5 reports tenths.
    chart=((11.80,0),(12.09,25),(12.39,50),(12.64,75),(12.88,100))
    prefix=f'{voltage:.1f} V  ·  '
    if voltage>=13.0:return prefix+'Est. unavailable'
    if voltage<11.8:return prefix+'Below chart'
    for (lo,a),(hi,b) in zip(chart,chart[1:]):
        if voltage<=hi:
            estimate=a+(b-a)*(voltage-lo)/(hi-lo)
            return prefix+f'≈{5*round(estimate/5)}%'
    return prefix+'≈100%'

# E46 LSZ STEUERN_IO output bytes 4..6. No ignition or switch emulation.
LAMPS={
    'Parking lights':(0x02,0x48,0x08),
    'Low beams':(0,0x06,0),
    'High beams':(0,0x30,0),
    'Front fog lights':(0,0,0x01),
    'Rear fog lights':(0,0,0x10),
    'Left indicators':(0x20,0,0x24),
    'Right indicators':(0xc0,0,0x80),
    'Hazards':(0xe0,0,0xa4),
    'Brake lights':(0x19,0,0),
    'Number plate':(0,0,2),
    'Interior lights':None,
}
# This LSZ reports the visually verified low-beam command on different bits.
LAMP_FEEDBACK={'Low beams':bytes.fromhex('00 30 00')}
FLASH={'Left indicators','Right indicators','Hazards'}
LSZ_ID=bytes.fromhex('d0 10 a0 06 93 68 32 24 35 30 14 48 03 09 36 ee')
GM_ID=bytes.fromhex('00 10 a0 83 45 46 07 32 06 46 13 43 18 01 45 49')

class DemoTimer:
    def __init__(self,event,deadline):
        self.event,self.deadline=event,deadline
    def is_set(self):
        return self.event.is_set() or time.monotonic()>=self.deadline
    def wait(self,delay):
        self.event.wait(max(0,min(delay,self.deadline-time.monotonic())))
        return self.is_set()

def light_test(path,selection,cancel,show,log,preview=False,deadline=None):
    if selection!='Demo' or deadline is None:
        return light_cycle(path,selection,cancel,show,log,preview)
    clock=DemoTimer(cancel,deadline)
    lap=0
    while not clock.is_set():
        lap+=1
        log(f'Demo cycle {lap}')
        light_cycle(path,selection,clock,show,log,preview)
    return ('Stopped' if cancel.is_set() else 'Timer finished')+(' • preview only' if preview else ' • verify lamps visually')

def light_cycle(path,selection,cancel,show,log,preview=False,*,latched=False,monitor=None):
    from itertools import count as forever
    from contextlib import nullcontext
    steps=list(LAMPS) if selection=='Demo' else [selection]
    if not all(item in LAMPS for item in steps):raise ValueError('Unknown light')
    def ask(addr,data):
        return body_request(port,data,log,addr)
    def exterior():
        data=ask(208,b'\x0b')[3:-1]
        if len(data)!=32:raise RuntimeError('Unexpected LSZ status length')
        return data
    class Enabled:
        def is_set(self):return not cancel.is_set()
    def output(name,on):
        if preview:return True
        if name=='Interior lights':
            return body_request(port,bytes((12,96,int(on))),log,0,Enabled() if on else None)
        else:
            packet=bytearray(neutral)
            if on:packet[4:7]=bytes(LAMPS[name])
            return body_request(port,b'\x0c'+packet,log,208,Enabled() if on else None)
    if not preview and not path:raise RuntimeError('Select a connected adapter first')
    with (nullcontext() if preview else serial.Serial(path,9600,parity='E',timeout=.45,write_timeout=.4,exclusive=True)) as port:
        if not preview:
            if ask(0,b'\0')!=GM_ID:raise RuntimeError('Unrecognized body module')
            if any(LAMPS[name] for name in steps):
                if ask(208,b'\0')!=LSZ_ID:raise RuntimeError('Unexpected lighting module')
                baseline=exterior()
                if any(baseline[4:7]) or baseline[0]&0x20 or baseline[1]&0x1f or baseline[2:4] not in (b'\xff\xff',b'\xfe\xfe'):
                    raise RuntimeError('Exterior lamps or switches active. Park, turn lights off and release the brake pedal.')
                # Retain analog values. Keep stalk inputs neutral and output masks clear.
                neutral=bytearray(baseline)
                neutral[:9]=bytes.fromhex('00 00 ff ff 00 00 00 00 00')
                neutral[15:17]=b'\xff\xff'
            if 'Interior lights' in steps:
                data=ask(0,b'\x0b\x00')[3:-1]
                if len(data)!=29:raise RuntimeError('Unexpected body status')
                if data[12]&1:
                    if len(steps)==1:raise RuntimeError('Interior lights already on. Close doors and let them fade first.')
                    steps.remove('Interior lights')
                    log('Interior already on • skipped')
        for index,name in enumerate(steps,1):
            if cancel.is_set():break
            blinking=name in FLASH
            count=(3 if len(steps)>1 else 10) if blinking else 1
            for _ in (forever() if latched and blinking else range(count)):
                if cancel.is_set():break
                if monitor:monitor(port)
                if cancel.is_set():break
                activated=True
                try:
                    activated=output(name,True) is not None
                    if not activated:break
                    show(name,index,len(steps),True)
                    hold=.42 if blinking else (2 if len(steps)>1 else 10)
                    if not preview and not blinking and LAMPS[name]:
                        end=time.monotonic()+hold
                        if not cancel.wait(.3):
                            actual=exterior()[4:7]
                            log(name+' • requested '+bytes(LAMPS[name]).hex(' ')+' • reported '+actual.hex(' '))
                            if actual!=LAMP_FEEDBACK.get(name,bytes(LAMPS[name])):
                                raise RuntimeError(name+' • output not confirmed by lighting module')
                        hold=max(0,end-time.monotonic())
                    if latched and not blinking:
                        while not cancel.wait(1):
                            if monitor:monitor(port)
                            if cancel.is_set():break
                            if LAMPS[name] and exterior()[4:7]!=LAMP_FEEDBACK.get(name,bytes(LAMPS[name])):
                                raise RuntimeError(name+' • output changed, check lamps')
                    else:
                        cancel.wait(hold)
                finally:
                    try:
                        if activated:output(name,False)
                    except Exception as exc:
                        raise RuntimeError('Release unconfirmed. Check lights and switches before driving.') from exc
                    show(name,index,len(steps),False)
                if cancel.wait(.35 if blinking else .45):break
            if not preview and (latched or not cancel.is_set()) and LAMPS[name] and any(exterior()[4:7]):
                raise RuntimeError('Exterior outputs still active. Check the lights before continuing.')
    return ('Stopped' if cancel.is_set() else 'Finished')+(' • preview only' if preview else ' • verify lamps visually')

def light_panel(parent,get_path,log,Gtk,GLib,Gdk):
    panel=Gtk.Window(title='E46  /  Lighting tests',transient_for=parent,modal=True)
    panel.set_default_size(610,440)
    box=Gtk.Box(orientation=Gtk.Orientation.VERTICAL,spacing=14,margin=22)
    panel.add(box)
    def add(widget):
        box.pack_start(widget,False,False,0)
        return widget
    title=add(Gtk.Label(xalign=0))
    title.set_markup('<span size="xx-large" weight="bold">Lighting tests</span>')
    add(Gtk.Label(xalign=0,label='Park off the road, engine off, ignition II. Keep beams away from people and traffic.'))
    preview=add(Gtk.CheckButton(label='Preview only • no commands sent to the car'))
    preview.set_active(True)
    options=add(Gtk.Box(spacing=10))
    loop=Gtk.CheckButton(label='Loop demo for')
    minutes=Gtk.SpinButton.new_with_range(1,60,1)
    minutes.set_value(5)
    minutes.set_numeric(True)
    minutes.set_sensitive(False)
    loop.connect('toggled',lambda b:minutes.set_sensitive(b.get_active()))
    options.add(loop);options.add(minutes);options.add(Gtk.Label(label='minutes'))
    countdown=Gtk.Label(xalign=1,hexpand=True)
    options.add(countdown)
    ticker=None
    grid=add(Gtk.Grid(column_spacing=8,row_spacing=8,column_homogeneous=True))
    info=add(Gtk.Label(label='Choose a light for a 10-second test, or run the demo once or on a timer.',wrap=True,xalign=0))
    bar=add(Gtk.ProgressBar())
    buttons=add(Gtk.Box(spacing=10,homogeneous=True))
    demo=Gtk.Button(label='Run demo')
    off=Gtk.Button(label='Off / Stop')
    demo.get_style_context().add_class('suggested-action')
    off.get_style_context().add_class('destructive-action')
    buttons.add(demo);buttons.add(off)
    off.set_sensitive(False)
    event=threading.Event()
    items={}
    def stop(*_):
        if off.get_sensitive():info.set_text('Stopping lighting test…')
        event.set()
        return False
    def update(name,index,total,on):
        for label,b in items.items():
            style=b.get_style_context()
            if label==name and on:style.add_class('suggested-action')
            else:style.remove_class('suggested-action')
        bar.set_fraction((index-int(on))/total)
        if on:log(f'Lamp test {index}/{total} • {name}')
        info.set_text(('Preview' if preview.get_active() else 'Vehicle test')+f'   {index}/{total}   •   {name}   •   '+('On' if on else 'Off'))
    def done(result):
        nonlocal ticker
        if ticker is not None:
            GLib.source_remove(ticker)
            ticker=None
            if result.startswith('Timer finished'):
                countdown.set_text('00:00')
                bar.set_fraction(1)
            else:countdown.set_text('')
        info.set_text(result)
        off.set_sensitive(False)
        for widget in (grid,demo,preview,options):widget.set_sensitive(True)
        for b in items.values():b.get_style_context().remove_class('suggested-action')
        log(result)
    def begin(name):
        nonlocal ticker
        if off.get_sensitive():return
        simulated=preview.get_active()
        path=None if simulated else get_path()
        if not simulated and not path:
            info.set_text('Connect one HX D-CAN adapter and refresh USB.')
            return
        for widget in (grid,demo,preview,options):widget.set_sensitive(False)
        off.set_sensitive(True);off.grab_focus()
        bar.set_fraction(0)
        info.set_text('Starting preview…' if simulated else 'Checking module and lights…')
        event.clear()
        countdown.set_text('')
        deadline=None
        if name=='Demo' and loop.get_active():
            minutes.update()
            duration=60*minutes.get_value_as_int()
            deadline=time.monotonic()+duration
            def tick():
                remaining=max(0,int(deadline-time.monotonic()+.999))
                countdown.set_text(f'{remaining//60:02d}:{remaining%60:02d} remaining')
                return True
            tick()
            ticker=GLib.timeout_add(200,tick)
        log(('Preview • ' if simulated else 'Lighting test • ')+name)
        def worker():
            try:
                result=light_test(path,name,event,lambda *args:GLib.idle_add(update,*args),
                                  lambda line:GLib.idle_add(log,line),simulated,deadline)
            except Exception as exc:result=str(exc)
            GLib.idle_add(done,result)
        threading.Thread(target=worker,daemon=True).start()
    for i,name in enumerate(LAMPS):
        b=Gtk.Button(label=name)
        items[name]=b
        b.connect('clicked',lambda _,n=name:begin(n))
        grid.attach(b,i%3,i//3,1,1)
    def mode_changed(button):
        demo.set_label('Run demo' if button.get_active() else 'Run demo on car')
        info.set_text('Preview only • USB stays idle.' if button.get_active() else 'Vehicle mode • switch exterior lights off first. Check each lamp visually.')
    preview.connect('toggled',mode_changed)
    demo.connect('clicked',lambda _:begin('Demo'))
    off.connect('clicked',stop)
    panel.connect('focus-out-event',stop)
    panel.connect('key-press-event',lambda _,e:stop() if e.keyval==Gdk.KEY_Escape else False)
    def close(*_):
        stop()
        return off.get_sensitive()
    panel.connect('delete-event',close)
    panel.show_all()
    return panel

def gui(args):
    import gi
    gi.require_version('Gtk','3.0')
    from gi.repository import Gtk,Gdk,GLib
    w=Gtk.Window(title='E46  /  K-Line Diagnostics  •  v1.12')
    w.set_default_size(780,630)
    w.connect('destroy',Gtk.main_quit)
    box=Gtk.Box(orientation=Gtk.Orientation.VERTICAL,spacing=14,margin=22)
    w.add(box)
    def add(item,expand=False):
        box.pack_start(item,expand,expand,0)
        return item
    title=add(Gtk.Label(xalign=0))
    title.set_markup('<span size="xx-large" weight="bold">E46   /   Diagnostics and controls  ·  1.12</span>')
    add(Gtk.Label(label='K mode   •   Ignition II, engine off   •   Windows and sunroof • Esc to stop',xalign=0))
    power=add(Gtk.Box(spacing=12))
    volts=Gtk.Label(xalign=0)
    stamp=Gtk.Label(xalign=0,hexpand=True)
    live=Gtk.CheckButton(label='Live • 10 s')
    sample=Gtk.Button(label='Read voltage')
    for item in (volts,stamp,live,sample):power.add(item)
    volts.set_text('Battery   — V')
    stamp.set_text('GM5 supply • KL30E')
    power.set_tooltip_text('Estimated charge from a resting 12 V lead-acid battery chart. Ignition and accessories can lower the GM5 reading. No estimate below 11.8 V or at 13 V and above.')
    add(Gtk.Label(label='Charge estimate assumes a rested battery. Ignition and accessories can lower the reading.',xalign=0,wrap=True))
    status=add(Gtk.Label(xalign=0,selectable=True,wrap=True))
    row=add(Gtk.Box(spacing=8))
    bodyrow=add(Gtk.Grid(column_spacing=10,row_spacing=6))
    scroll=add(Gtk.ScrolledWindow(),True)
    view=Gtk.TextView(editable=False,monospace=True,wrap_mode=Gtk.WrapMode.WORD_CHAR,
                      left_margin=14,right_margin=14,top_margin=12,bottom_margin=12)
    scroll.add(view)
    buf=view.get_buffer()
    css=Gtk.CssProvider()
    css.load_from_data(b'textview text { background: #102337; color: #d5efff; } button {padding: 8px 14px;}')
    Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(),css,600)
    trace=[]
    def log(line):
        if trace:
            trace.append(f'{time.monotonic()-trace[0]:.3f}s  {line}')

        buf.insert(buf.get_end_iter(),line+'\n')
        view.scroll_to_mark(buf.get_insert(),0,False,0,0)
    def refresh():
        paths=detect()
        path=args.port or (paths[0] if len(paths)==1 else None)
        if path:
            ok=os.access(path,6)
            status.set_text(os.path.realpath(path)+('   •   Ready for test' if ok else '   •   Serial access needed'))
        else:status.set_text('Multiple cables • select one with --port' if paths else 'Connect the HX D-CAN cable')
        access.set_visible(bool(path and path in paths and not os.access(path,6)))
        return path
    def voltage_done(value,note):
        volts.set_markup('<span size="large" weight="bold">Battery   '+value+'</span>')
        stamp.set_text(note)
        row.set_sensitive(True)
        bodyrow.set_sensitive(True)
        sample.set_sensitive(True)
    def measure(*_):
        if not row.get_sensitive():return
        paths=detect()
        path=args.port or (paths[0] if len(paths)==1 else None)
        if not path or not os.access(path,6):
            voltage_done('— V','Check USB and serial access')
            return
        row.set_sensitive(False)
        bodyrow.set_sensitive(False)
        sample.set_sensitive(False)
        stamp.set_text('Reading GM5 supply…')
        def read():
            try:
                value=windows(path,'voltage',lambda _:None)
                GLib.idle_add(voltage_done,battery_label(value),'GM5 KL30E  •  '+time.strftime('%H:%M:%S'))
            except Exception:
                GLib.idle_add(voltage_done,'— V','No reading • check ignition and cable')
        threading.Thread(target=read,daemon=True).start()
    def poll_voltage():
        if live.get_active() and w.is_active():measure()
        return True
    sample.connect('clicked',measure)
    live.connect('toggled',lambda b:measure() if b.get_active() else None)
    GLib.timeout_add_seconds(10,poll_voltage)
    def finish(result):
        sample.set_sensitive(True)
        row.set_sensitive(True)
        running.clear()
        for child in bodyrow.get_children():child.set_sensitive(True)
        stop.set_sensitive(False)
        refresh()
        status.set_text(result)
        log('\n'+result)
        if trace:
            try:
                dest=Path(__file__).resolve().parent/'E46-body.log'
                with dest.open('a',encoding='utf8') as f:
                    f.write('\n'.join(trace[1:])+'\n\n')
            except OSError as exc:
                log('Could not save log: '+str(exc))
            trace.clear()
    def start(action):
        if not row.get_sensitive():return
        held=None
        if ':' in action and not action.startswith('doors:'):
            running.set()
            held=running
        path=refresh()
        if not path:
            running.clear()
            return
        sample.set_sensitive(False)
        row.set_sensitive(False)
        for child in bodyrow.get_children():
            child.set_sensitive(child is stop and held is not None)
        buf.set_text('')
        if ':' in action or action=='shd':
            trace.append(time.monotonic())
            log(time.strftime('%Y-%m-%d %H:%M:%S')+'  '+action)
        status.set_text('Requesting access…' if action=='access' else 'Checking vehicle…')
        if held is not None:
            status.set_text(('Opening' if action.endswith(':open') else 'Closing')+' • Stop or Esc to cancel')
            stop.grab_focus()
        def worker():
            try:
                if action=='access':
                    dev=os.path.realpath(path)
                    if path not in detect() or not dev.startswith('/dev/ttyUSB') or not dev[11:].isdigit():
                        raise RuntimeError('Reconnect the HX cable.')
                    r=subprocess.run(['/usr/bin/pkexec','/usr/bin/setfacl','-m',f'u:{os.getuid()}:rw',dev])
                    result='Access granted until unplugged' if r.returncode==0 and os.access(path,6) else 'Access unavailable • see README'
                elif action in ('body','shd') or ':' in action:
                    result=windows(path,action,lambda line:GLib.idle_add(log,line),held)
                else:
                    result=run(path,action=='scan',lambda line:GLib.idle_add(log,line))
            except Exception as e:
                GLib.idle_add(log,str(e))
                result='Could not complete '+action
            GLib.idle_add(finish,result)
        threading.Thread(target=worker,daemon=True).start()
    def button(label,fn):
        b=Gtk.Button(label=label)
        b.connect('clicked',lambda _:fn())
        row.add(b)
        return b
    button('Refresh USB',refresh)
    access=button('Grant access…',lambda:start('access'))
    button('Test connection',lambda:start('test'))
    button('Read codes',lambda:start('scan')).get_style_context().add_class('suggested-action')
    button('Check body module',lambda:start('body'))
    running=threading.Event()
    def cancel(*args):
        if running.is_set():
            running.clear()
            status.set_text('Stopping…')
        return False
    stop=Gtk.Button(label='Stop')
    stop.get_style_context().add_class('destructive-action')
    stop.connect('clicked',cancel)
    stop.set_sensitive(False)
    bodyrow.attach(stop,3,4,1,1)
    bodyrow.attach(Gtk.Label(label='Windows + roof',xalign=0),0,4,1,1)
    for col,op in enumerate(('open','close'),1):
        b=Gtk.Button(label=op.title()+' all')
        b.connect('clicked',lambda _,a='everything:'+op:start(a))
        bodyrow.attach(b,col,4,1,1)
    w.connect('key-press-event',lambda _,event:cancel() if event.keyval==Gdk.KEY_Escape else False)
    w.connect('focus-out-event',cancel)
    def closing(*args):
        cancel()
        return not row.get_sensitive()
    controls=[('Driver front','driver'),('Passenger front','passenger'),
              ('Driver rear','rear_driver'),('Passenger rear','rear_passenger'),
              ('All windows','all'),('Sunroof','roof')]
    for i,(label,key) in enumerate(controls):
        col=(i%2)*3
        caption=Gtk.Label(label=label,xalign=0,hexpand=True)
        if col:caption.set_margin_start(18)
        bodyrow.attach(caption,col,i//2,1,1)
        for offset,op in enumerate(('open','close'),1):
            name=op.title()+' fully'
            b=Gtk.Button(label=name)
            b.get_accessible().set_name(label+' '+name)
            b.connect('clicked',lambda _,a=key+':'+op:start(a))
            bodyrow.attach(b,col+offset,i//2,1,1)
    bodyrow.attach(Gtk.Label(label='Doors',xalign=0),0,3,1,1)
    for col,label in enumerate(('Lock','Unlock','Status'),1):
        b=Gtk.Button(label=label)
        b.connect('clicked',lambda _,a=label.lower():start('doors:'+a))
        bodyrow.attach(b,col,3,1,1)
    check=Gtk.Button(label='Read sunroof status')
    check.connect('clicked',lambda _:start('shd'))
    bodyrow.attach(check,4,4,2,1)
    def lighting(*_):
        if not row.get_sensitive():return
        row.set_sensitive(False)
        panel=light_panel(w,refresh,log,Gtk,GLib,Gdk)
        panel.connect('destroy',lambda *_:row.set_sensitive(True))
    lights=Gtk.Button(label='Lighting tests…')
    lights.get_style_context().add_class('suggested-action')
    lights.connect('clicked',lighting)
    bodyrow.attach(lights,4,3,2,1)
    def copy():
        Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).set_text(buf.get_text(*buf.get_bounds(),False),-1)
    button('Copy log',copy)
    log('Test connection checks for a valid ECU response.\nRead codes checks stored and pending emissions faults.\n\nGrant access requests permission for this adapter until unplugged.')
    w.connect('delete-event',closing)
    w.show_all()
    refresh()
    if not args.port:measure()
    Gtk.main()

if __name__=='__main__':
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--port',help='raw K-line serial device')
    ap.add_argument('action',nargs='?',choices=['test','scan','gui'],default='gui')
    args=ap.parse_args()
    if args.action=='gui':gui(args)
    else:
        paths=detect()
        if not args.port and len(paths)>1:sys.exit('Select a cable with --port')
        try:
            result=run(args.port or (paths[0] if paths else None),args.action=='scan',print)
            print(result)
            if result.startswith('Partial'):sys.exit(2)
        except (RuntimeError,OSError,ValueError) as e:sys.exit(str(e))
