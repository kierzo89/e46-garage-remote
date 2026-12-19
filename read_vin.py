"""Read Mode 09 PID 02 without logging the full VIN."""
import re
import e46 as e
def decode(replies):
    parts={}
    for ecu,p in replies:
        if len(p)==7 and p[:2]==b'\x49\x02':
            parts.setdefault(ecu,{})[p[2]]=p[3:]
    for group in parts.values():
        if sorted(group)==[1,2,3,4,5]:
            vin=b''.join(group[i] for i in range(1,6)).lstrip(b'\0')
            if re.fullmatch(b'[A-HJ-NPR-Z0-9]{17}',vin):return vin.decode()
if __name__=='__main__':
    path,=e.detect()
    with e.serial.Serial(path,10400,timeout=.005,write_timeout=.4,exclusive=True) as s:
        scanner=e.Scanner(s,lambda _:None)
        print(scanner.run(False))
        response=scanner.ask(bytes([9,2]))
        vin=decode(response)
        print('VIN suffix '+vin[-7:] if vin else 'No complete VIN. Reply lengths: '+str([len(p) for _,p in response]))
