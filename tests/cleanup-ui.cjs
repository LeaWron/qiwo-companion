const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
const html=fs.readFileSync(require('node:path').join(__dirname,'../dist/index.html'),'utf8');
const script=fs.readFileSync(require('node:path').join(__dirname, '../dist/app.js'), 'utf8');
function element(tagName){return {tagName,value:'',textContent:'',children:[],hidden:false,disabled:false,checked:false,scrolls:0,scrollIntoView(){this.scrolls++;},setAttribute(k,v){this[k]=v;},appendChild(n){this.children.push(n);},replaceChildren(...n){this.children=n;}};}
async function scenario(frontend,supported=true){
 const nodes=new Map([...html.matchAll(/id="([^"]+)"/g)].map(m=>[m[1],element()]));const node=id=>nodes.get(id),calls=[];
 let error,hold,holdExecution,releaseExecution,cancelled;const path='sync/old/words.userdb.txt';
 const inventory={currentDeviceId:'current',remoteStatus:'ok',manifestStatus:'ok',localComplete:true,remoteComplete:true,warnings:[],devices:[{id:'current',isCurrent:true,fileCount:1},{id:'old',isCurrent:false,fileCount:1},{id:'empty',isCurrent:false,fileCount:0}],files:[{path,deviceId:'old',category:'snapshot',issues:[],remote:{size:7}}]};
 const invoke=async(name,args)=>{
  calls.push([name,args]);
  if(name==='frontend_info')return {frontend,syncApplySupported:true,cleanupSupported:supported,userDir:'/fixture',deviceId:'current'};
  if(name==='load_config')return {serverUrl:'http://fixture/dav',deviceId:'current'};
  if(name==='fcitx_status')return {state:'idle'};
  if(name==='startup_action')return '';
  if(name==='inspect_sync_content')return inventory;
  if(name==='preview_sync_cleanup'){
    const result={id:'a'.repeat(64),plan:{files:args.selection.deviceId==='empty'?{}:{[path]:{remote:{size:7}}},directories:['sync/'+(args.selection.deviceId||'old')]},backupPath:'/fixture/backups/a'};
    if(hold)return new Promise(resolve=>{hold=()=>resolve(result);});return result;
  }
  if(name==='cancel_sync_cleanup')return true;
  if(name==='execute_sync_cleanup'){
    if(holdExecution)return new Promise((resolve,reject)=>{releaseExecution=()=>reject(Error('任务已取消，请重新扫描'));});
    if(error)throw Error(error);
    if(cancelled)return {complete:false,remoteDeleted:[],localRemoved:[],backupPath:'',message:'清理已取消，尚未开始写入'};
    inventory.files=[];
    return {complete:true,remoteDeleted:[path],localRemoved:[],remoteDirectoriesDeleted:['sync/old'],localDirectoriesRemoved:[],directoriesKept:['本机 sync/old/'],backupPath:'/fixture/backups/a'};
  }
 };
 const context=vm.createContext({window:{__TAURI__:{core:{invoke}}},document:{addEventListener(){},getElementById:node,querySelector:()=>element(),createElement:element},clearTimeout(){},setTimeout:()=>{}});
 vm.runInContext(script,context);await new Promise(setImmediate);
 assert.equal(nodes.has('openManaged'),false);assert.equal(nodes.has('managedPanel'),false);
 assert.doesNotMatch(script,/invoke\("managed_/,'no migration bridge remains in shipped UI');
 await node('inspectContent').onclick();
 if(!supported){
  assert.equal(node('contentFiles').children[0].children.some(n=>n.tagName==='input'),false);
  assert.match(node('contentWarnings').textContent,/更新.*输入法/);
  return;
 }await node('contentDevices').children[1].children.find(n=>n.tagName==='button').onclick();
 assert.match(node('cleanupDetails').textContent,/拟清理设备残留/);assert.match(node('cleanupDetails').textContent,/本机备份/);
 assert.equal(node('executeCleanup').disabled,true);await node('executeCleanup').onclick();assert.equal(calls.filter(([n])=>n==='execute_sync_cleanup').length,0);
 node('cleanupApproved').checked=true;node('cleanupApproved').onchange();assert.equal(node('executeCleanup').disabled,true,'other writers must be paused explicitly');
 node('cleanupPaused').checked=true;node('cleanupPaused').onchange();assert.equal(node('executeCleanup').disabled,false);
 await node('executeCleanup').onclick();assert.match(node('cleanupOutcome').textContent,/清理完成/);assert.equal(node('executeCleanup').disabled,true);
 assert.equal(calls.filter(([n])=>n==='inspect_sync_content').length,2,'successful cleanup re-scans actual contents');
 assert.equal(node('contentFiles').children.length,0,'deleted files disappear from the rendered inventory');
 assert.equal(node('cleanupOutcome').scrolls,2,'progress and final outcome are brought into view');
 assert.match(node('cleanupOutcome').textContent,/移除空目录：云端 1/);assert.match(node('cleanupOutcome').textContent,/仍有内容，已保留/);
 const execution=calls.find(([n])=>n==='execute_sync_cleanup')[1];assert.deepEqual(Object.keys(execution).sort(),['id','otherSyncPaused']);assert.equal(execution.otherSyncPaused,true);
 await node('executeCleanup').onclick();assert.equal(calls.filter(([n])=>n==='execute_sync_cleanup').length,1,'old plan cannot be replayed');
 await node('contentDevices').children[1].children.find(n=>n.tagName==='button').onclick();error='文件已变化，备份已保留';node('cleanupPaused').checked=node('cleanupApproved').checked=true;
 await node('executeCleanup').onclick();assert.match(node('cleanupOutcome').textContent,/重新扫描/);assert.equal(node('executeCleanup').disabled,true);
 assert.equal(calls.filter(([n])=>n==='inspect_sync_content').length,3,'partial failure also re-scans');
 await node('contentDevices').children[2].children.find(n=>n.tagName==='button').onclick();assert.match(node('cleanupDetails').textContent,/0 个文件、1 个候选空目录/);assert.match(node('cleanupPaths').children[0].textContent,/sync\/empty\//);
 hold=true;const preview=node('contentDevices').children[1].children.find(n=>n.tagName==='button').onclick();await new Promise(setImmediate);vm.runInContext('invalidateContent()',context);hold();await preview;
 assert.equal(node('cleanupPreview').hidden,true,'settings change discards stale preview');assert.equal(node('executeCleanup').disabled,true);
 assert.equal(calls.some(([n])=>['run_sync','save_config','redeploy'].includes(n)),false);
 error=null;hold=false;holdExecution=true;await node('inspectContent').onclick();
 await node('contentDevices').children[1].children.find(n=>n.tagName==='button').onclick();
 node('cleanupPaused').checked=node('cleanupApproved').checked=true;
 const pending=node('executeCleanup').onclick();await new Promise(setImmediate);
 assert.equal(node('cancelCleanup').disabled,false);assert.equal(node('save').disabled,true);
 await node('cancelCleanup').onclick();
 assert.equal(calls.find(([name])=>name==='cancel_sync_cleanup')[1].id,'a'.repeat(64));
 assert.match(node('cleanupOutcome').textContent,/已请求取消/);
 releaseExecution();await pending;
 assert.match(node('cleanupOutcome').textContent,/任务已取消/);assert.equal(node('cancelCleanup').disabled,true);
 holdExecution=false;cancelled=true;
 await node('contentDevices').children[1].children.find(n=>n.tagName==='button').onclick();
 node('cleanupPaused').checked=node('cleanupApproved').checked=true;
 await node('executeCleanup').onclick();
 assert.match(node('cleanupOutcome').textContent,/清理已取消/);
 assert.doesNotMatch(node('cleanupOutcome').textContent,/清理完成|本机备份：/,'an unstarted cancellation cannot claim success or backup');

}
(async()=>{
 for(const frontend of ['fcitx5-rime','weasel','squirrel','ibus-rime','qiwo-android']) { await scenario(frontend); await scenario(frontend,false); }
 console.log('PASS: shared cleanup on Android and desktop; fresh inventory after success/failure/cancellation, visible outcomes, confirmations and stale-plan protection');
})().catch(e=>{console.error(e);process.exitCode=1;});
