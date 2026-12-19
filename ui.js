const $ = id => document.getElementById(id)
let errorUntil=0, job=null, epoch=0, polling=false, busy=true, online=false
async function api(op,fields={},keepalive=false){
  const r=await fetch('/api',{method:'POST',
    body:JSON.stringify({op,...fields}),keepalive,signal:AbortSignal.timeout(3500)})
  const data=await r.json()
  if(!r.ok) throw Object.assign(new Error(data.error),{status:r.status})
  return data
}
function disable(value,action=''){
  busy=value
  document.querySelectorAll('article button').forEach(b=>{
    const active=b.dataset.lamp===action
    b.disabled=value&&!active
    if(b.dataset.lamp){
      b.setAttribute('aria-checked',String(active))
      b.textContent=active?'On':'Off'
    }
  })
}
async function refresh(){
  if(polling)return
  polling=true
  try{
    const s=await api('state',{watch:$('live').checked&&!document.hidden})
    online=true
    $('cable').textContent=s.cable
    renderBattery(s)
    $('activity').textContent=({'screen:wipe':'FRONT WIPERS','screen:wash':'SCREEN WASH'})[s.action] || s.action || 'STATUS'
    if(s.busy||Date.now()>=errorUntil)$('result').textContent=s.lamp ? (s.action.startsWith('preview:')?'Preview only · ':'Vehicle · ')+s.lamp : s.result
    $('log').textContent=s.log.join('\n')
    disable(s.busy,s.action)
  }catch(e){
    renderBattery({battery:'unavailable'})
    online=false
    disable(true)
    $('result').textContent='Disconnected. Check the vehicle directly.'
    $('cable').textContent='Offline'
  }finally{polling=false}
}
function stop(){
  epoch++
  job=null
  api('stop',{},true).catch(()=>{$('result').textContent='Stop unconfirmed. Check vehicle.'})
}
function leave(){
  if(job)stop()
  else epoch++
}
window.onblur=window.onpagehide=leave
document.onvisibilitychange=()=>{if(document.hidden)leave()}
document.onkeydown=e=>{if(e.key==='Escape')stop()}
$('stop').onclick=stop
async function pulse(id){
  if(job!==id)return
  try{await api('pulse',{id});setTimeout(()=>pulse(id),300)}
  catch(e){
    if(job!==id)return
    if(e.status)job=null
    else setTimeout(()=>pulse(id),100)
  }
}
async function start(action,label,minutes=0){
  if(!online||busy||document.hidden)return
  errorUntil=0
  const turn=++epoch
  disable(true)
  try{
    const {id}=await api('start',{action,minutes})
    if(id&&turn===epoch&&!document.hidden){job=id;pulse(id)}
  }catch(e){$('result').textContent=e.message; errorUntil=Date.now()+4000}
  refresh()
}
function button(parent,label,action,context=''){
  const b=document.createElement('button')
  b.textContent=label
  b.onclick=()=>typeof action==='function'?action():start(action,label+' '+context)
  parent.append(b)
}
for(const [id,name] of Object.entries({test:'Test connection',scan:'Read faults',body:'Verify GM5',voltage:'Read voltage',shd:'Roof status','doors:status':'Lock status'}))button($('checks'),name,id)
$('toot').onclick=()=>start('toot','Toot')
$('wipe').onclick=()=> $('wipe').getAttribute('aria-checked')==='true' ? stop() : start('screen:wipe','Front wipers')
$('wash').onclick=()=>start('screen:wash','Screen wash')
for(const op of ['status','lock','unlock'])button($('doors'),op[0].toUpperCase()+op.slice(1),'doors:'+op,'doors')
for(const [id,name] of Object.entries({driver:'Driver front',passenger:'Passenger front',rear_driver:'Driver rear',rear_passenger:'Passenger rear',roof:'Sunroof',all:'All windows',everything:'Windows + roof'})){
  const row=document.createElement('div')
  row.className='row'
  row.append(document.createElement('span'))
  row.firstChild.textContent=name
  button(row,'Open',id+':open',name)
  button(row,'Close',id+':close',name)
  $('panes').append(row)
}
for(const name of ['Parking lights','Low beams','High beams','Front fog lights','Rear fog lights','Left indicators','Right indicators','Hazards','Brake lights','Number plate','Interior lights']){
  const row=document.createElement('div')
  row.className='row'
  const label=document.createElement('span')
  label.textContent=name
  const toggle=document.createElement('button')
  const action='lamp:'+name
  toggle.dataset.lamp=action
  toggle.setAttribute('role','switch')
  toggle.setAttribute('aria-label',name)
  toggle.onclick=async()=>{
    if(toggle.getAttribute('aria-checked')==='true'){
      epoch++
      job=null
      toggle.disabled=true
      try{await api('lamp-off',{action})}
      catch{$('result').textContent='Release unconfirmed. Check lights.'}
      refresh()
    }else start(action,name)
  }
  row.append(label,toggle)
  $('lights').append(row)
}
document.querySelectorAll('nav button').forEach((b,i)=>b.onclick=()=>{
  leave()
  document.querySelectorAll('article').forEach((a,j)=>a.hidden=i!==j)
  document.querySelectorAll('nav button').forEach((n,j)=>n.classList.toggle('selected',i===j))
})
setInterval(()=>{if(!document.hidden)refresh()},900)
function renderBattery(s){
  const state=s.battery
  const labels={charging:'Likely charging',unknown:'Charging unconfirmed',low:'Low voltage',critical:'Very low voltage',high:'High voltage',stale:'Reading paused',unavailable:s.reading?'Checking supply…':'Reading unavailable'}
  const warnings={low:'Battery low. Turn off unnecessary loads and check the charger.',critical:'Very low battery voltage. Stop testing and check the charger.',high:'High supply voltage. Check the charger mode.'}
  $('battery').dataset.state=state
  $('volts').textContent=s.voltage||'— V'
  $('sample').textContent=s.sampled?'Last read '+s.sampled:''
  $('charge').textContent=labels[state]
  const alertBox=$('batteryAlert')
  const message=warnings[state]||''
  if(alertBox.textContent!==message)alertBox.textContent=message
  alertBox.hidden=!message
}
$('live').onchange=refresh
disable(true); refresh()
