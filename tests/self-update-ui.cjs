const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
const html=fs.readFileSync(require('node:path').join(__dirname,'../dist/index.html'),'utf8');
class Node {
 constructor(){this.value='';this.children=[];this.disabled=false;this.hidden=false;}
 set textContent(t){this.text=t;this.children=[];}get textContent(){return this.text||'';}
 appendChild(n){this.children.push(n);}replaceChildren(){this.children=[];}
}
async function scenario(frontend,success,confirmation=false,supported=true){
 const nodes=new Map([...html.matchAll(/id="([^"]+)"/g)].map(m=>[m[1],new Node()]));const calls=[];
 let finish;
 const invoke=async(name,args)=>{
  calls.push([name,args]);
  if(name==='frontend_info')return {frontend,cleanupSupported:true,syncApplySupported:supported,systemInstall:false,companionVersion:'0.1.17',userDir:'/fixture'};
  if(name==='load_config')return {serverUrl:'',remotePath:'',username:'',password:'',deviceId:'fixture',autoSyncMinutes:0};
  if(name==='startup_action')return '';
  if(name==='sync_pending_state')return null;
  if(name==='fcitx_status')return {state:'idle'};
  if(name==='check_update')return {ok:true,text:'new versions',companionVersion:'0.1.18',canInstall:true,imeVersion:'0.1.9'};
  if(name==='self_update'){assert.equal(args.version,'0.1.18');return new Promise(resolve=>finish=resolve);}
  throw Error('Unexpected command '+name);
 };
 const ctx=vm.createContext({window:{__TAURI__:{core:{invoke}}},document:{addEventListener(){},getElementById:id=>nodes.get(id),querySelector:()=>new Node(),createElement:()=>new Node(),createTextNode:text=>({textContent:text})},clearTimeout(){},setTimeout(){}});
 vm.runInContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8'),ctx);await new Promise(setImmediate);
 vm.runInContext('nativeBusy=true',ctx);await nodes.get('checkUpdate').onclick();
 let button=nodes.get('status').children.find(n=>n.textContent==='更新助手');assert(button.disabled);
 await button.onclick();assert(!calls.some(([name])=>name==='self_update'));
 vm.runInContext('nativeBusy=false',ctx);await nodes.get('checkUpdate').onclick();
 button=nodes.get('status').children.find(n=>n.textContent==='更新助手');
 assert(nodes.get('status').children.some(n=>n.textContent==='更新输入法'),'independent update choices remain available');
 const pending=button.onclick();await new Promise(setImmediate);
 assert(nodes.get('sync').disabled);await vm.runInContext('pollUpdate()',ctx);
 assert(!calls.some(([name])=>['install_ime_update','fcitx_update_status','restart_fcitx_assistant'].includes(name)),'assistant update cannot invoke input-method installer/restart');
 finish({ok:success,awaitingConfirmation:confirmation,text:success?'reopening':'failed, existing version retained'});await pending;
 assert.equal(nodes.get('sync').disabled,!supported || (success && !confirmation),'failed assistant update restores controls; successful update awaits restart');
}
(async()=>{for(const frontend of ['fcitx5-rime','ibus-rime','platform-default']){await scenario(frontend,false);await scenario(frontend,true);}await scenario('qiwo-android',true,true);await scenario('platform-default',false,false,false);console.log('PASS: independent assistant updates on Fcitx5, IBus and macOS; task exclusion, input method untouched and failure recovery');})().catch(e=>{console.error(e);process.exitCode=1;});
