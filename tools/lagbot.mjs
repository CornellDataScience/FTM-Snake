// Load/latency rig (Node 22+, no dependencies).
//   node tools/lagbot.mjs <ws-url> <bots> <seconds> [jitter]
// N bots join, ready up and steer clockwise (rounds restart automatically).
// Bot 0 reports state inter-arrival, lateness against the 100 ms server clock
// (what the client's jitter buffer must absorb), turn input -> turn visible
// latency ("jitter" sends turns at a random phase of the tick), and bytes per
// message type. Needs >= 2 bots to start a round. Do not point it at a server
// other people are playing on. Bots send `leave` when finished.
const URL = process.argv[2]; const N = +process.argv[3] || 8; const SECS = +process.argv[4] || 60;
const JITTER = process.argv[5]==="jitter";
const DIRS = ["right","down","left","up"];
const OFF = {up:[0,-1],down:[0,1],left:[-1,0],right:[1,0]};
const heading = (s) => { if (s.length<2) return null; const [[hx,hy],[nx,ny]]=s; if(hx!==nx) return hx>nx?"right":"left"; if(hy!==ny) return hy>ny?"down":"up"; return null; };
const stats = (a) => { if(!a.length) return "n=0"; a=[...a].sort((x,y)=>x-y); const p=q=>a[Math.min(a.length-1,Math.floor(a.length*q))]; const m=a.reduce((x,y)=>x+y,0)/a.length; const sd=Math.sqrt(a.reduce((x,y)=>x+(y-m)**2,0)/a.length); return `n=${a.length} min ${a[0].toFixed(1)} p50 ${p(.5).toFixed(1)} mean ${m.toFixed(1)} p95 ${p(.95).toFixed(1)} p99 ${p(.99).toFixed(1)} max ${a[a.length-1].toFixed(1)} sd ${sd.toFixed(1)}`; };
const SOCKS=[]; const bytes = {}; const counts = {};
const interArrival = []; const lateness=[]; let idx=0; const offs=[]; const latency = [];
let t0 = performance.now(); let lastState = null;
function bot(i) {
  const ws = new WebSocket(URL); SOCKS.push(ws); let id=null, dirIdx=0, seq=0, steps=0, pending=null, inRound=false, lastHead=null;
  ws.onopen = () => { ws.send(JSON.stringify({type:"join",name:"lagbot"+i})); setInterval(()=>{ if(ws.readyState===1) ws.send('{"type":"heartbeat"}')},100); };
  ws.onmessage = (ev) => {
    const now = performance.now(); const raw = ev.data; const m = JSON.parse(raw);
    if (i===0) { bytes[m.type]=(bytes[m.type]||0)+raw.length; counts[m.type]=(counts[m.type]||0)+1; }
    if (m.type==="welcome") { id=m.player_id; ws.send('{"type":"set_ready","ready":true}'); }
    if (m.type==="lobby") { const me=m.players.find(p=>p.id===id); if(me && !me.ready && !inRound) ws.send('{"type":"set_ready","ready":true}'); }
    if (m.type==="game_over") { inRound=false; pending=null; setTimeout(()=>{ if(ws.readyState===1) ws.send('{"type":"set_ready","ready":true}')},300); }
    if (m.type==="state") {
      inRound=true;
      if (i===0) { if (lastState!==null) { if(now-lastState>1000){offs.length=0; idx=0;} interArrival.push(now-lastState);} lastState=now; idx++; offs.push(now-idx*100); if(offs.length>30) offs.shift(); if(offs.length>=10) lateness.push(now-idx*100-Math.min(...offs)); }
      const me=m.state.snakes.find(s=>s.id===id); if(!me||!me.alive) return;
      const h=heading(me.segments);
      if (pending && pending.at!==Infinity && h===pending.dir) { if(i===0) latency.push(now-pending.at); pending=null; }
      steps++;
      if (steps%6===0 && !pending) { // turn clockwise every 6 cells
        const cur=h; dirIdx=(DIRS.indexOf(cur)+1)%4; const d=DIRS[dirIdx];
        pending={dir:d,at:Infinity};
        setTimeout(()=>{ if(ws.readyState===1){ ws.send(JSON.stringify({type:"direction",direction:d,sequence:seq++})); if(pending) pending.at=performance.now(); } }, JITTER?Math.random()*100:0);
      }
    }
  };
}
for (let i=0;i<N;i++) setTimeout(()=>bot(i), i*50);
setTimeout(()=>{
  const secs=(performance.now()-t0)/1000;
  console.log("state inter-arrival ms:", stats(interArrival));
  console.log("state lateness vs 100ms clock (what jitter buffer must absorb) ms:", stats(lateness));
  console.log("turn input -> turn visible ms:", stats(latency));
  for (const k of Object.keys(bytes)) console.log(`${k}: ${counts[k]} msgs, ${(bytes[k]/counts[k]).toFixed(0)} B avg, ${(bytes[k]/secs/1024).toFixed(1)} KB/s`);
  console.log("total KB/s per client:", (Object.values(bytes).reduce((a,b)=>a+b,0)/secs/1024).toFixed(1));
  for (const w of SOCKS) { try { w.send('{"type":"leave"}'); w.close(); } catch {} }
  setTimeout(()=>process.exit(0), 500);
}, SECS*1000+2000);
