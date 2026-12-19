"""Pico 2 W MicroPython tabletop demonstration. Indicators only."""
from machine import Pin
import time, sys, select

leds = [Pin(i, Pin.OUT, value=0) for i in (16,17,18)]
buttons = [Pin(i, Pin.IN, Pin.PULL_UP) for i in range(2,7)]
conditions = [False, False, False]
previous = [False]*5
phase = 'idle'
started = beat = time.ticks_ms()
poll = select.poll()
poll.register(sys.stdin, select.POLLIN)
buf = ''
remote = False

def display():
    for led, name in zip(leds, ('idle','checking','running')):
        led.value(phase == name)

def update(command,now):
    global phase, started, beat, remote
    if command == 'PING':
        beat = now
    if command in ('1','2','3'):
        i = int(command)-1
        conditions[i] = not conditions[i]
    if command == 'STOP' or not all(conditions) or not buttons[4].value():
        phase = 'idle'
    elif command in ('PLAY','LOCAL') and phase == 'idle':
        phase, started, beat, remote = 'checking', now, now, command=='PLAY'
    elapsed = time.ticks_diff(now,started)
    if elapsed >= 31000 or (remote and time.ticks_diff(now,beat)>1800):
        phase = 'idle'
    elif phase=='checking' and elapsed>=1000:
        phase='running'
    display()

try:
    last=time.ticks_ms()
    while True:
        now=time.ticks_ms()
        for i,pin in enumerate(buttons):
            down=not pin.value()
            if down and not previous[i]:
                update(('1','2','3','LOCAL','STOP')[i],now)
            previous[i]=down
        for _ in range(32):
            if not poll.poll(0):break
            c=sys.stdin.read(1)
            if not c:break
            if c=='\n':
                update(buf.strip(),now)
                buf=''
            else:buf=(buf+c)[-32:]
        update('',now)
        if time.ticks_diff(now,last)>=200:
            print('BENCH',phase,''.join('1' if x else '0' for x in conditions))
            last=now
        time.sleep_ms(40)
finally:
    for led in leds:led.off()
