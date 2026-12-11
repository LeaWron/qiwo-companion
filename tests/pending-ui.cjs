const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
const html=fs.readFileSync(require('node:path').join(__dirname,'../dist/index.html'),'utf8');
const script=fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8');
function element(tagName){return {tagName,value:'',textContent:'',children:[],hidden:false,disabled:false,checked:false,setAttribute(k,v){this[k]=v;},appendChild(n){this.children.push(n);},replaceChildren(...n){this.children=n;}};}
const change=(id,path,purpose='configuration',operation='modified')=>({id,path,purpose,operation});
async function scenario(frontend){
 const nodes=new Map([...html.matchAll(/id="([^"]+)"/g)].map(m=>[m[1],element()])),node=id=>nodes.get(id),calls=[];
 node('pendingFiles').hidden=true;
 let pending={fileSync:{outcome:'failed'},pendingMerge:[change('m1','sync/old/words.userdb.txt','learning-snapshot')],
  pendingDeploy:[change('d1','default.custom.yaml'),change('d2','default.custom.yaml'),change('d3','foo.schema.yaml','schema'),change('d4','base.dict.yaml','dictionary')],
  unknown:[change('u1','sync/old/<img src=x>.txt','unknown')],applyTasks:[],nativeTask:null};
 let polling,finishDeployment;
 const invoke=async(name,args)=>{
  calls.push([name,args]);
  if(name==='frontend_info')return {frontend,syncApplySupported:true,cleanupSupported:true,userDir:'/fixture',deviceId:'current'};
  if(name==='load_config')return {serverUrl:'http://fixture/dav',deviceId:'current'};
  if(name==='startup_action')return '';
  if(name==='fcitx_status')return {state:pending.nativeTask?.phase||'idle'};
  if(name==='sync_pending_state')return JSON.parse(JSON.stringify(pending));
  if(name==='cancel_native_sync'){assert.equal(args.id,pending.nativeTask.id);pending.nativeTask.cancelRequested=true;return true;}
  if(name==='merge_pending_sync'){pending.nativeTask={id:'a'.repeat(64),phase:'waiting-merge',kind:'merge'};return {ok:true,text:'任务已排队'};}
  if(name==='redeploy'){
   pending.nativeTask={id:'b'.repeat(64),phase:'deploying',kind:'deploy'};
   return new Promise(resolve=>{finishDeployment=()=>{
    pending.pendingDeploy=[change('new','default.custom.yaml')]; // new generation must survive
    pending.nativeTask.phase='succeeded';resolve({ok:true,text:'部署批次已完成'});
   };});
  }
 };
 const context=vm.createContext({window:{__TAURI__:{core:{invoke}}},document:{addEventListener(){},getElementById:node,querySelector:()=>element(),createElement:element},clearTimeout(){},setTimeout:(fn,ms)=>{if(ms<=5000)polling=fn;}});
 if(frontend==='qiwo-android'){
   delete context.window.__TAURI__;
   let start;
   context.document.addEventListener=(name,fn)=>{if(name==='DOMContentLoaded') start=fn;};
   context.window.QiwoAndroid={postMessage:async raw=>{
     const {id,command,args}=JSON.parse(raw);
     const value=await invoke(command,args);
     context.window.__QIWO_ASSISTANT__.complete({id,ok:true,value});
   }};
   vm.runInContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/mobile-host.js'),'utf8'),context);
   start();
 }else vm.runInContext(script,context);
 await new Promise(setImmediate);
 assert.match(node('pendingStatus').textContent,/文件同步：未全部完成/);
 assert.match(node('pendingStatus').textContent,/词库尚未合并：1/);
 assert.match(node('pendingStatus').textContent,/另有 3 个配置/,'count files rather than event generations');
 assert.equal(calls.some(([name])=>['run_sync','redeploy','merge_pending_sync'].includes(name)),false,'reading persistent state never mutates or deploys');
 node('viewPending').onclick();assert.equal(node('pendingFiles').hidden,false);
 assert(node('pendingFiles').children.some(n=>n.textContent.includes('<img src=x>')),'paths rendered as text');
 await node('mergePending').onclick();assert.equal(node('status').className,'','accepted merge is not completion');
 assert.match(node('pendingStatus').textContent,/词库尚未合并/);
 assert.equal(node('mergePending').disabled,true);
 await node('cancel').onclick();assert.equal(calls.find(([n])=>n==='cancel_native_sync')[1].id,'a'.repeat(64));
 pending.nativeTask.phase='cancelled';await polling();
 assert.match(node('pendingStatus').textContent,/词库尚未合并/,'waiting cancellation retains pending merge');
 pending.nativeTask.phase='interrupted';await polling();
 assert.equal(node('mergePending').disabled,false,'dead native owner must not disable retries forever');
 pending.nativeTask=null;pending.fileSync.outcome='succeeded';await polling();
 assert.match(node('pendingStatus').textContent,/词库尚未合并/,'successful file sync does not imply dictionary merge');
 pending.pendingMerge=[];pending.applyTasks=[{kind:'merge',outcome:'succeeded',changes:['m1']}];await polling();
 assert.match(node('pendingStatus').textContent,/词库合并完成/);
 assert.match(node('pendingStatus').textContent,/另有 3 个配置/,'later sync preserves existing deployment reminders');
 const deployment=node('deployPending').onclick();await new Promise(setImmediate);await polling();
 assert.match(node('pendingStatus').textContent,/另有 3 个配置/,'deployment acceptance must not clear reminders');
 assert.equal(node('deployPending').disabled,true);
 finishDeployment();await deployment;await polling();
 assert.match(node('pendingStatus').textContent,/另有 1 个配置/,'only acknowledged generation is cleared');
 pending.pendingDeploy=[];pending.unknown=[change('cache','sync/old/base.dict.yaml','snapshot-archive')];await polling();
 assert.equal(node('deployPending').disabled,true,'cached dictionary backups are not active deployment changes');
 assert.match(node('pendingStatus').textContent,/备份缓存/);
 assert.equal(calls.filter(([n])=>n==='redeploy').length,1,'only explicit deployment invokes the native deploy command');
}
(async()=>{for(const frontend of ['fcitx5-rime','weasel','squirrel','ibus-rime','qiwo-android'])await scenario(frontend);console.log('PASS: shared pending merge/deploy UI; partial outcomes, scoped cancellation, confirmation before completion, persistent reminders and generation-safe deployment');})().catch(e=>{console.error(e);process.exitCode=1;});
