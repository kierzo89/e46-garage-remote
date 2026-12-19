"""Read only GM5 remote status. Each sample releases the adapter."""
import time,sys,e46,serial
end=time.monotonic()+float(sys.argv[1])
last=None
n=0
while time.monotonic()<end:
    paths=e46.detect()
    if len(paths)!=1:break
    try:
        with serial.Serial(paths[0],9600,parity='E',timeout=.55,write_timeout=.4,exclusive=True) as p:
            if n==0 and e46.body_request(p,b'\0',lambda _:None)!=e46.GM_ID:break
            d=e46.body_request(p,b'\x0b\0',lambda _:None)[3:-1]
            if len(d)!=29:break
            v=(bool(d[13]&32),d[17]&113,d[18],d[19]&15)
            if v!=last:
                print(time.strftime('%T'),n,v,flush=True)
                last=v
            n+=1
    except (serial.SerialException, RuntimeError) as err:
        print(time.strftime("%T"),n,str(err),flush=True)
        time.sleep(.2)
print('samples',n)
