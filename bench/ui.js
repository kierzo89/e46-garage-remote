const el=id=>document.getElementById(id)
let flags=[false,false,false],phase='idle',start=0,port,writer,last=0,linked=false
const buttons=['In Park','Bonnet closed','Brake released'].map((name,i)=>{
 const row=document.createElement('div'),label=document.createElement('span'),b=document.createElement('button')
 row.className='row';label.textContent=name;b.setAttribute('aria-label',name)
 b.onclick=()=>{if(port)send(String(i+1));else{flags[i]=!flags[i];render()}}
 row.append(label,b);el('conditions').append(row);return b
})
function render(){
 const ready=flags.every(Boolean)
 if(!port){
   const elapsed=Date.now()-start
   if(!ready||elapsed>=31000)phase='idle'
   else if(phase==='checking'&&elapsed>=1000)phase='running'
 }
 buttons.forEach((b,i)=>{b.textContent=flags[i]?'Yes':'No';b.setAttribute('aria-pressed',String(flags[i]));b.disabled=!!port&&!linked})
 el('phase').textContent=({idle:'🔴 Idle',checking:'🟠 Checking',running:'🟢 Simulated run'})[phase]
 el('hint').textContent=ready?'Change any condition to stop the demo.':'Set all three conditions to Yes to run.'
 el('play').disabled=!ready||phase!=='idle'||(!!port&&!linked)
}
function send(cmd){if(writer&&linked)writer.write(new TextEncoder().encode(cmd+'\n')).catch(()=>{linked=false})}
function halt(){send('STOP');phase='idle';render()}
el('stop').onclick=halt
el('play').onclick=()=>{if(port)send('PLAY');else{start=Date.now();phase='checking';render()}}
document.onvisibilitychange=()=>{if(document.hidden)halt()}
window.onpagehide=halt
el('usb').onclick=async()=>{
 if(!navigator.serial){el('note').textContent='USB needs a desktop browser supporting Web Serial. Simulation is available here.';return}
 halt();el('usb').disabled=true
 let reader
 try{
  port=await navigator.serial.requestPort({filters:[{usbVendorId:0x2e8a}]})
  flags.fill(false);render()
  await port.open({baudRate:115200})
  reader=port.readable.getReader()
  const decoder=new TextDecoder()
  let buf=''
  el('source').textContent='Waiting for Pico firmware'
  while(true){
   const {value,done}=await reader.read()
   if(done)break
   const lines=(buf+decoder.decode(value,{stream:true})).split('\n')
   buf=lines.pop().slice(-128)
   for(const line of lines){
    const match=line.trim().match(/^BENCH (idle|checking|running) ([01]{3})$/)
    if(!match)continue
    if(!writer)writer=port.writable.getWriter()
    last=Date.now();linked=true;phase=match[1];flags=[...match[2]].map(x=>x==='1')
    el('source').textContent='PICO USB · LED DEMO'
    el('note').textContent='Connected. Unplug USB to return to simulation.'
    render()
   }
  }
 }catch(e){el('note').textContent=e.message}
 finally{
  linked=false;reader?.releaseLock();writer?.releaseLock();writer=null
  if(port)await port.close().catch(()=>{})
  port=null;phase='idle';flags.fill(false);el('source').textContent='BROWSER SIMULATION';el('usb').disabled=false;render()
 }
}
setInterval(()=>{
 if(linked&&Date.now()-last>1500){linked=false;phase='idle';flags.fill(false);el('source').textContent='USB signal lost'}
 if(!document.hidden)send('PING')
 render()
},400)
render()
