'use strict';

// 仅界面偏好与搜索关键词留在浏览器。密钥始终由启动端处理。
const themeQuery=matchMedia('(prefers-color-scheme: dark)');
function applyTheme(mode){
  document.documentElement.dataset.mode=mode==='auto'?(themeQuery.matches?'dark':'light'):mode;
  byId('bloom').src=document.documentElement.dataset.mode==='dark'?'/spore-reversed.svg':'/spore-logo.svg';
  for(const button of document.querySelectorAll('[data-theme]'))button.setAttribute('aria-pressed',String(button.dataset.theme===mode));
}
for(const button of document.querySelectorAll('[data-theme]'))button.onclick=()=>{
  remember('theme',button.dataset.theme);applyTheme(button.dataset.theme);
};
themeQuery.onchange=()=>applyTheme(recall('theme','auto'));
applyTheme(recall('theme','auto'));

const prefs=byId('settings'),editor=byId('editor'),form=byId('editForm');
for(const b of prefs.querySelectorAll('[data-tab]'))b.onclick=()=>settings(b.dataset.tab);
byId('openSettings').onclick=byId('railSettings').onclick=()=>settings();
byId('railFolder').onclick=()=>settings('folders');
byId('addProject').onclick=byId('addFolder').onclick=()=>editProject();
byId('addModel').onclick=()=>editModel();
function settings(tab='models'){
  if(!snapshot)return;
  set('manageError','');
  for(const b of prefs.querySelectorAll('[data-tab]')){
    const current=b.dataset.tab===tab;
    b.setAttribute('aria-pressed',String(current));byId(b.dataset.tab).hidden=!current;
  }
  const rows=byId('profiles');rows.replaceChildren();
  for(const p of snapshot.models){
    const row=append(rows,'div','');row.className='item';
    const details=append(row,'div','');
    append(details,'b',p.name+(p.id===snapshot.default?' · 默认':''));
    const status=!p.enabled?'已停用':!p.trusted?'待授权端点':!p.ready?'待配置凭证':'已配置';
    append(details,'p',p.provider+' · '+status);details.title=p.endpoint;
    rowButton(row,'测试',()=>testModel(p)).disabled=!p.enabled || !p.ready || !!active();
    rowButton(row,'编辑',()=>editModel(p));
  }
  if(!rows.children.length)append(rows,'p','还没有模型。添加后即可在输入框旁选择。');
  const folders=byId('folderList');folders.replaceChildren();
  for(const p of snapshot.projects){
    const row=append(folders,'div','');row.className='item';
    const details=append(row,'div','');append(details,'b',p.name);append(details,'p',p.path);
    rowButton(row,'打开',()=>{prefs.close();switchChat('',p.id);});
    rowButton(row,'编辑',()=>editProject(p));
  }
  if(!folders.children.length)append(folders,'p','添加独立的本地资料目录，可在项目中开启多段对话。');
  if(!prefs.open)prefs.showModal();
}
function testModel(p){
  if(goal.value || attachments.length)return set('manageError','请先处理当前草稿和附件，再发起测试。');
  prefs.close();
  review('测试模型连接？',p.model+' · '+p.endpoint,'将新建普通会话，发送「请仅回复 OK」，不携带历史、工具或目录。','只允许一次请求，可能产生费用。','确认测试',{
    ticket:snapshot.ticket,profile:p.id,files:false,confirmed:true,goal:'请仅回复 OK',settings:{calls:1,output:Math.min(16,p.output),tools:[]}
  });
}
function field(label,key,value,type='text',wide=false){
  const box=append(byId('editFields'),'label','');if(wide)box.className='wide';
  const options=Array.isArray(type);
  const input=append(box,options?'select':'input','');input.name=key;
  if(options)for(const [v,title] of type)input.add(new Option(title,v));
  else input.type=type;
  if(type==='checkbox'){
    input.checked=value;box.append(' '+label);box.classList.add('check');
  }else{
    box.prepend(label);input.value=value;input.required=true;
    if(type==='text')input.maxLength=key==='path'||key==='endpoint'?1024:128;
  }
  return input;
}
function beginEdit(title,help,remove){
  set('editorTitle',title);set('editHelp',help);set('editError','');byId('editFields').replaceChildren();
  byId('removeItem').hidden=!remove;
  byId('removeItem').onclick=()=>{
    const project=remove.kind==='remove_project';
    if(window.confirm(project?'移除项目后会话仅供回看，磁盘文件不会删除。确认移除？':'删除该模型配置？已有对话不会被删除。'))saveChange(remove);
  };
}
let editorTicket;
function openEditor(change){
  editorTicket=snapshot.ticket;form.onsubmit=e=>{e.preventDefault();saveChange(change());};editor.showModal();
}
function editModel(p){
  beginEdit(p?'编辑模型':'添加模型','填写完整端点，不要填写密钥。协议由端点路径决定：Responses 使用 /responses，其他路径使用 Chat Completions。',p && {kind:'remove_model',id:p.id});
  const name=field('显示名称','name',p?.name || '');
  const provider=field('服务商','provider',p?.provider || '');
  const endpoint=field('API 地址','endpoint',p?.endpoint || '','url',true);endpoint.placeholder='完整 HTTPS 端点';
  const model=field('模型 ID','model',p?.model || '');
  const protocol=field('API 协议','protocol',p?.endpoint.endsWith('/responses')?'responses':'chat',[['chat','Chat Completions'],['responses','Responses']]);
  endpoint.oninput=()=>{protocol.value=endpoint.value.trim().endsWith('/responses')?'responses':'chat';};
  protocol.onchange=()=>{
    if(endpoint.value)endpoint.value=endpoint.value.replace(/(?:\/responses|\/chat\/completions)?\/?$/,'')+(protocol.value==='responses'?'/responses':'/chat/completions');
  };
  const calls=field('请求上限','calls',p?.calls ?? 8,'number');calls.min=1;calls.max=24;
  const output=field('输出 Token 上限','output',p?.output ?? 1024,'number');output.min=1;output.max=2048;
  const enabled=field('启用模型','enabled',p?.enabled ?? true,'checkbox');
  const preferred=field('设为默认模型','preferred',p?p.id===snapshot.default:!snapshot.default,'checkbox');
  openEditor(()=>({kind:'save_model',preferred:preferred.checked,model:{id:p?.id || 0,name:name.value.trim(),provider:provider.value.trim(),model:model.value.trim(),endpoint:endpoint.value.trim(),calls:+calls.value,output:+output.value,enabled:enabled.checked}}));
}
function editProject(p,selected){
  if(!snapshot)return;
  if(!p && selected===undefined)return chooseFolder('',value=>editProject(null,value));
  beginEdit(p?'项目设置':'添加项目','直接关联目录，不复制文件。仅添加已获准外发的独立资料目录，不要选择主目录、仓库或存放凭证的目录。',p && {kind:'remove_project',id:p.id});
  const path=field('项目文件夹','path',p?.path ?? selected,'text',true);
  path.placeholder='输入或粘贴目录路径';path.readOnly=!!p;
  if(!p && snapshot.profiles.length){
    const list=append(byId('editFields'),'datalist','');list.id='authorized';path.setAttribute('list',list.id);
    for(const dir of new Set(snapshot.profiles.map(v=>v.workspace)))list.append(new Option(dir,dir));
  }
  const name=field('项目名称','name',p?.name || '');name.placeholder='默认使用目录名';name.required=false;
  const models=snapshot.models.filter(m=>m.enabled).map(m=>[m.id,m.name]);
  const model=field('默认模型','model',p?.model || 0,[[0,'跟随全局'],...models]);
  const read=field('读取文本','read',p?p.tools.includes('read_text'):true,'checkbox');
  const find=field('查找资料','find',p?p.tools.includes('find'):true,'checkbox');
  function normalize(){
    let value=path.value.trim().replaceAll('\\','/');
    value=value.replace(/^([a-z]):\//i,(_,d)=>'/mnt/'+d.toLowerCase()+'/').replace(/^\/\/(wsl\.localhost|wsl\$)\/[^/]+\//i,'/');
    return value.replace(/\/+$/,'');
  }
  const consent=field('授权按需只读，允许发送确认时将相关内容提供给所选模型','consent',false,'checkbox',true);consent.required=true;
  if(!p){
    const label=path.parentElement, row=document.createElement('div');
    row.className='wide projectPath';label.replaceWith(row);row.append(label);
    path.oninput=()=>{
      path.title=path.value;
      name.placeholder=normalize().split('/').pop() || '默认使用目录名';
      consent.checked=false;set('editError','');
    };
    path.oninput();
    rowButton(row,'浏览',()=>chooseFolder(normalize(),value=>{
      if(value){path.value=value;path.oninput();}
      else{path.focus();path.select();}
    }),'folder').setAttribute('aria-haspopup','dialog');
  }
  openEditor(()=>({kind:'save_project',id:p?.id || '',name:name.value.trim(),path:normalize(),authorized:consent.checked,model:+model.value,tools:[...(read.checked?['read_text']:[]),...(find.checked?['find']:[])]}));
  if(!p)(selected?name:path).focus();
}
async function saveChange(change){
  if(busy)return;
  const creating=change.kind==='save_project' && !change.id;
  const prior=new Set(snapshot.projects.map(p=>p.id));
  busy=true;controls();byId('saveItem').disabled=true;
  try{
    if(creating && snapshot.projects.some(p=>p.path===change.path)){
      editor.close();prefs.close();busy=false;return switchChat('',snapshot.projects.find(p=>p.path===change.path).id);
    }
    await post('control',{action:'manage',ticket:editorTicket,change});
    editor.close();await refresh();busy=false;
    if(creating){
      const p=snapshot.projects.find(p=>!prior.has(p.id));
      if(p){
        prefs.close();expanded.add(p.id);
        if(!chatId){projectId=p.id;startSelection(null);}
        historyList();closeOverlays();
        if(chatId && !goal.value && !attachments.length)await switchChat('',p.id);
      }
    }else if(change.kind==='remove_project' && change.id===projectId && !chatId){projectId='';startSelection(null);historyList();}
    if(prefs.open)settings(change.kind.endsWith('project')?'folders':'models');
    if(!chatId && !projectId && !profile())startSelection(null);
  }catch(e){set('editError',e.message);}
  finally{busy=false;byId('saveItem').disabled=false;controls();}
}
byId('clearChats').onclick=()=>{
  if(active() || busy)return set('manageError','请先等当前任务结束。');
  prefs.close();review('删除全部对话？','将删除所有项目及普通会话中的聊天记录。','项目、模型配置和源文件不受影响。','删除后无法恢复。','删除全部对话',{action:'clear',ticket:snapshot.ticket});
};

const finder=byId('finder'),queryBox=byId('search'),scopeBox=byId('scope'),results=byId('results');
let searchSeq=0,searchTimer,cursor=-1;
function recentQueries(){
  const stored=recall('recent',[]);return Array.isArray(stored)?stored.filter(q=>typeof q==='string').slice(0,20):[];
}
function recordQuery(q){
  if(q)remember('recent',[q,...recentQueries().filter(s=>s.toLowerCase()!==q.toLowerCase())].slice(0,20));
}
byId('clearHistory').onclick=byId('forget').onclick=()=>{
  remember('recent',[]);if(finder.open)findMatches();else set('manageError','已清空搜索记录。');
};
function openSearch(){
  if(!listing || busy)return;
  queryBox.value='';scopeBox.replaceChildren(new Option('全部对话与项目','*'),new Option('普通会话',''));
  for(const p of snapshot.projects)scopeBox.add(new Option('项目 · '+p.name,p.id));
  finder.showModal();findMatches();queryBox.focus();
}
byId('searchButton').onclick=byId('phoneSearch').onclick=byId('railSearch').onclick=openSearch;
function highlight(parent,text,q){
  const at=q?text.toLowerCase().indexOf(q.toLowerCase()):-1;
  if(at<0){parent.textContent=text;return;}
  parent.append(text.slice(0,at));append(parent,'mark',text.slice(at,at+q.length));parent.append(text.slice(at+q.length));
}
async function findMatches(){
  clearTimeout(searchTimer);const seq=++searchSeq,q=queryBox.value.trim(),scope=scopeBox.value;
  cursor=-1;results.replaceChildren();const recent=recentQueries();
  byId('clearHistory').hidden=!!q || !recent.length;
  if(!q && recent.length){
    append(results,'h3','最近搜索');
    for(const word of recent){
      const row=append(results,'div','');row.className='line';
      rowButton(row,word,()=>{queryBox.value=word;queryBox.focus();findMatches();},'search').className='hit';
      action(row,'x','删除记录 · '+word,()=>{remember('recent',recent.filter(s=>s!==word));findMatches();});
    }
  }
  function result(title,description,handler,kind){
    const b=rowButton(results,'',()=>{recordQuery(q);finder.close();handler();},kind);b.className='hit';
    const content=b.querySelector('span');highlight(append(content,'b',''),title,q);
    highlight(append(content,'small',''),description,q);
  }
  if(q){
    for(const p of snapshot.projects){
      if((scope==='*' || scope===p.id) && p.name.toLowerCase().includes(q.toLowerCase()))result(p.name,'项目 · '+p.path,()=>switchChat('',p.id),'folder');
    }
  }
  const rows=listing.list.filter(c=>scope==='*' || c.project===scope);
  let hits=rows.slice(0,8).map(c=>({chat:c.id}));
  if(q){
    try{hits=JSON.parse(await post('search',{query:q,scope}));}
    catch{if(seq===searchSeq)append(results,'p','搜索失败，请检查本机服务。');return;}
    if(seq!==searchSeq || !finder.open)return;
  }
  if(hits.length)append(results,'h3',q?'对话结果':'最近对话');
  for(const h of hits){
    const c=rows.find(c=>c.id===h.chat);if(!c)continue;
    const label=snapshot.projects.find(p=>p.id===c.project)?.name || (c.project?'已移除项目':'普通会话');
    result(c.title,label+' · '+(h.snippet || new Date(c.time*1000).toLocaleDateString('zh-CN')),()=>switchChat(c.id,c.project,h.turn),'chat');
  }
  if(!results.children.length)append(results,'p',q?'没有匹配的对话或项目。':'暂无搜索记录和对话。');
}
queryBox.oninput=()=>{clearTimeout(searchTimer);searchSeq++;cursor=-1;results.replaceChildren();searchTimer=setTimeout(findMatches,120);};
scopeBox.onchange=findMatches;
queryBox.onkeydown=e=>{
  if(e.isComposing || e.keyCode===229)return;
  const items=results.querySelectorAll('.hit');
  if(e.key==='Enter'){
    e.preventDefault();if(items[cursor])items[cursor].click();else{recordQuery(queryBox.value.trim());findMatches();}
  }else if(['ArrowDown','ArrowUp'].includes(e.key) && items.length){
    e.preventDefault();items[cursor]?.classList.remove('current');
    cursor=e.key==='ArrowDown'?(cursor+1)%items.length:cursor<=0?items.length-1:cursor-1;
    items[cursor].classList.add('current');items[cursor].scrollIntoView({block:'nearest'});
  }
};
finder.onclick=e=>{
  const r=finder.getBoundingClientRect();if(e.target===finder && (e.clientX<r.left || e.clientX>r.right || e.clientY<r.top || e.clientY>r.bottom))finder.close();
};
finder.onclose=()=>{clearTimeout(searchTimer);searchSeq++;results.replaceChildren();queryBox.value='';};
refresh();
