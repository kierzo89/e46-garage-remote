from pathlib import Path
from xml.sax.saxutils import escape
import gi
gi.require_version('Rsvg','2.0')
from gi.repository import Rsvg
root=Path(__file__).parent
out=['<svg xmlns="http://www.w3.org/2000/svg" width="1440" height="1130" viewBox="0 0 1440 1130">']
ink='#132943'; blue='#1262ac'; gnd='#43576b'; teal='#06665c'
def rect(x,y,w,h,c,r=12):
 out.append(f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{c}"/>')
def txt(x,y,s,n=19,c=ink,b=400,a='start'):
 out.append(f'<text x="{x}" y="{y}" font-family="DejaVu Sans" font-size="{n}" font-weight="{b}" fill="{c}" text-anchor="{a}">{escape(s)}</text>')
def line(d,c=gnd,w=3):
 out.append(f'<path d="{d}" stroke="{c}" fill="none" stroke-width="{w}" stroke-linejoin="round" stroke-linecap="round"/>')
def dot(x,y,c=gnd,r=5):
 out.append(f'<circle cx="{x}" cy="{y}" r="{r}" fill="{c}"/>')
rect(0,0,1440,1130,'#f0f5f9',0)
txt(56,56,'BMW E46   /   320Ci COUPÉ   •   BD12   /   RHD AUTOMATIC   /   MS43   •   7 545 150',20,blue,700)
txt(56,120,'Factory starter and authorisation circuits',46,ink,700)
txt(56,164,'Selected factory paths only. Connector references are for identification. No aftermarket splice points are verified.',21)
rect(50,200,1340,605,'white')
def box(x,y,title,sub,detail):
 rect(x,y,360,134,'#e4f0f9')
 txt(x+20,y+36,title,22,blue,700)
 txt(x+20,y+73,sub,20)
 txt(x+20,y+107,detail,18)
def arrow(x,y,x2):
 line(f'M{x} {y} H{x2} m-12 -7 l12 7 -12 7',teal,4)
box(84,260,'A7000  /  Transmission','Selector position signal','X70003  •  pin 3')
box(84,566,'Key and ring antenna','Factory key authentication','Signal path shown schematically')
rect(551,300,340,395,teal)
for y,t,n in [(351,'A836   /   EWS 3.3',26),(392,'Connector X1659',20),(448,'Pin 6   •   P/N input',21),(501,'Factory key check',20),(554,'Internal starter relay',20),(607,'Pin 4   •   coded enable',21),(651,'Factory wiring retained',17)]:
 txt(721,y,t,n,'white',700,'middle')
arrow(444,333,551);arrow(444,635,551)
box(992,260,'M6510  /  Starter','Factory starter circuit','S_50  •  via factory EWS relay')
box(992,566,'A6000  /  Siemens MS43','Coded engine start enable','X60004  •  pin 33')
arrow(891,333,992);arrow(891,635,992)
txt(498,310,'S_L2',16,teal,700,'middle')
txt(941,611,'D_EWS',16,teal,700,'middle')
txt(84,758,'BMW WDS     SP0000007256  •  Interface signals                       SP0000014365  •  Starter control',20,ink,700)
rect(50,834,1340,251,ink)
txt(84,885,'PICO 2 W   /   NO DIRECT VEHICLE CONNECTION',24,'#ffce88',700)
txt(84,935,'The present firmware drives LEDs only. Leave the Pico and relay contacts disconnected from these circuits.',21,'white')
txt(84,984,'A vehicle installation requires a compatible remote-start interface with independent Park, bonnet and brake',21,'white')
txt(84,1019,'interlocks and factory key authorisation. The MS43 model number does not define that interface.',21,'white')
out.append('</svg>')
svg=''.join(out)
(root/'factory.svg').write_text(svg)
Rsvg.Handle.new_from_data(svg.encode()).get_pixbuf().savev(str(root/'factory.png'),'png',[],[])
