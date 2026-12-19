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
txt(50,48,'BMW   /   2003 E46 320Ci AUTOMATIC   •   PICO 2 W     •     BENCH ONLY',18,blue,700)
txt(50,108,'Remote-start simulator wiring',44,ink,700)
rect(48,135,1344,74,'#ffebce')
txt(70,166,'USB power only. Keep all Pico pins disconnected from the vehicle.',23,'#763700',700)
txt(70,194,'The switches simulate vehicle conditions. The outputs drive LEDs only. There is no engine-start output.',18,'#763700')
rect(48,226,1344,630,'white')
txt(80,272,'01   /   PUSH BUTTONS',20,blue,700)
txt(80,303,'Normally open • internal pull-ups',17)
txt(720,263,'Laptop USB data cable',19,ink,700,'middle')
line('M720 278 V322',blue,7)
rect(576,312,288,504,teal,15)
rect(678,303,84,48,'#d6e1e9',5)
txt(720,334,'USB',18,ink,700,'middle')
for i in range(20):
 y=341+i*24
 for x in [588,852]:
  dot(x,y,'#eac879',8);dot(x,y,'#fbfaf1',4)
for i,s in enumerate(['PICO','2 W','TOP VIEW']):
 txt(720,520+i*36,s,22 if i<2 else 15,'white',700,'middle')
txt(720,653,'Pin 1 at top left',15,'white',400,'middle')
line('M88 389 H588')
txt(100,374,'Common ground',17,gnd,700)
txt(608,395,'3   GND',16,'white',700)
line('M88 389 V730')
for i,(p,s) in enumerate(zip([4,5,6,7,9],['In Park','Bonnet closed','Brake released','Run demo','Stop'])):
 y=341+(p-1)*24; z=470+i*65; x=416+i*30
 line(f'M88 {z} H300');dot(88,z);dot(300,z)
 line(f'M300 {z} l44 -18',ink)
 dot(354,z,blue);line(f'M354 {z} H{x} V{y} H588',blue)
 txt(110,z-10,s,18,ink,700)
 txt(608,y+6,f'{p}   GP{i+2}',16,'white',700)
txt(80,784,'Use opposite switch contacts.',17)
txt(80,812,'Released = open circuit. Pressed = GND.',17)
txt(926,272,'02   /   STATUS LEDs',20,blue,700)
txt(926,304,'One 330 Ω resistor per LED.',18)
txt(926,335,'Long leg (+) faces the resistor.',18)
txt(926,366,'Short leg (−) faces GND.',18)
txt(926,422,'Physical pin numbers are printed',17,gnd)
txt(926,447,'beside each GPIO on this drawing.',17,gnd)
for p in [24,23,22,21]:
 y=341+(40-p)*24
 txt(834,y+6,{24:'GP18   24',23:'GND   23',22:'GP17   22',21:'GP16   21'}[p],16,'white',700,'end')
line('M852 749 H1336 V526');line('M1336 749 V814')
txt(1356,750,'GND',14,gnd,700,'middle')
for i,(p,z,c,s) in enumerate([(24,526,'#00865b','Green • simulated run'),(22,773,'#b66a00','Amber • checking'),(21,814,'#cf3744','Red • idle')]):
 y=341+(40-p)*24
 line(f'M852 {y} H906 V{z} H965 l8 -8 12 16 12 -16 12 16 12 -16 8 8 H1090',c)
 dot(1108,z,c,18);txt(1108,z+5,'LED',12,'white',700,'middle')
 line(f'M1126 {z} H1336');dot(1336,z)
 txt(1072,z-8,'+',15,c,700);txt(1130,z-8,'−',15,ink,700)
 if i==0:txt(964,z-32,s,17,c,700)
 else:txt(1153,z-7,s,15,c,700)
txt(958,696,'330 Ω each',17,gnd)
rect(48,876,1344,222,ink)
txt(78,917,'03   /   CONNECTIONS AT THE LAPTOP',18,'#98d3ff',700)
for y,label,end in [(970,'USB data cable','Pico 2 W  •  LED demo'),(1040,'HX D-CAN cable','BMW OBD socket  •  existing diagnostics')]:
 txt(80,y,'Ubuntu laptop',20,'white',700)
 line(f'M270 {y-7} H365 M637 {y-7} H727','#89c9f8')
 txt(500,y,label,20,'white',400,'middle')
 txt(755,y,end,20,'white',700)
txt(78,1080,'Separate USB connections. The bench page has no connection to the BMW diagnostic commands.',17,'#c3d9ef')
out.append('</svg>')
svg=''.join(out)
(root/'wiring.svg').write_text(svg)
Rsvg.Handle.new_from_data(svg.encode()).get_pixbuf().savev(str(root/'wiring.png'),'png',[],[])
