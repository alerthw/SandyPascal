// Run with node launcher/ui/smoke.cjs. Simulate WebView IPC and check synchronous startup in both languages.
const fs = require('node:fs'), path = require('node:path'), log=console.log;
const read = file => fs.readFileSync(path.resolve(__dirname,'../..',file),'utf8');
const vm=require("vm"),assert=require("node:assert"),html=read("launcher/ui/index.html"),js=read("launcher/ui/app.js"),dict=Object.entries(JSON.parse(read('launcher/ui/en.json'))).sort((a,b)=>b[0].length-a[0].length);
function tr(s){let out='';while(s){let p=s.charCodeAt(0)>127&&dict.find(([k])=>s.startsWith(k));if(p){out+=p[1];s=s.slice(p[0].length)}else{out+=s[0];s=s.slice(1)}}return out}
async function test(lang){
 const ids=new Map(),calls=[],missed=new Set();
 function stub(){return {textContent:'',value:'',getContext(){return new Proxy({},{get:(o,k)=>o[k]||(()=>({addColorStop(){}}))})},style:{setProperty(){}},classList:{toggle(){},add(){},remove(){},contains(){return false}},dataset:{},options:[],getBoundingClientRect(){return {}},querySelector(){return stub()},querySelectorAll(){return []},addEventListener(){},add(){},appendChild(){},append(){},remove(){},showModal(){},close(){},setAttribute(){},replaceChildren(){}}}
 for(let m of html.matchAll(/\bid="([^"]*)"/g)){assert(!ids.has(m[1]),m[1]);ids.set(m[1],stub())}
 const doc={...stub(),readyState:'complete',documentElement:{lang,...stub()},getElementById(id){if(!ids.has(id))missed.add(id);return ids.get(id)||null},createElement:stub,createDocumentFragment:stub};
 for(let v of ids.values())v.elements=new Proxy({},{get:(o,k)=>o[k]??=stub()});
 const ctx={document:doc,console,addEventListener(){},setTimeout(){},clearTimeout(){},setInterval(){},clearInterval(){},Option:stub,confirm:()=>false,location:{},navigator:{},ipc:{postMessage(json){let {id,cmd}=JSON.parse(json);calls.push(cmd);let data=cmd==='get_bootstrap'?{version:'2.0.0',engine:{},f10:[],status:{},bindings:[]}:cmd==='platform'?{config:{mode:'auto'},hardware:{threads:16,cpu:'Test',ram:16384,gpus:[],storage:[]},plan:{gpu:{},cpu:'test',mesh:'emulated'}}:cmd==='cache_status'?{drives:[{id:'C',free:1e10,total:2e10,kind:'NVMe'}],current:'auto',path:'test',message:'',busy:false}:{};queueMicrotask(()=>ctx.__spResolve({id,ok:true,data}))}}};ctx.window=ctx;
 let at=js.indexOf('const RU_VAL'),body=lang==='en'?js.slice(0,at)+tr(js.slice(at)):js;
 new vm.Script(body,{filename:'app-'+lang+'.js'}).runInNewContext(ctx);await new Promise(r=>setImmediate(r));
 assert(calls.includes('ui_ready'));assert(calls.includes('get_bootstrap'));assert(calls.includes('platform'));
 ids.get('btn-tools').onclick();await new Promise(r=>setImmediate(r));assert(calls.includes('cache_status'));
 assert.deepEqual([...missed],[]);assert(!ids.get('toast').textContent,ids.get('toast').textContent);
 assert(ids.get('ver-badge').textContent.includes('Beta 2'));
 assert.equal(ids.get('cache-title').textContent,lang==='ru'?'Диск кэша':'Cache drive');
 log({lang,calls,missed:[...missed],version:ids.get('ver-badge').textContent,cache:ids.get('cache-title').textContent,toast:ids.get('toast').textContent});
}
test("ru").then(()=>test('en')).catch(e=>{log(e.stack);process.exitCode=1})
