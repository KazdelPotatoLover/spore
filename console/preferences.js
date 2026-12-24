'use strict';

// 仅界面偏好与搜索关键词留在浏览器，不保存 API Key。
const themeQuery=matchMedia('(prefers-color-scheme: dark)');
const themeButton=byId('toggleTheme');
function applyTheme(mode){
  const dark=mode==='dark' || (mode==='auto' && themeQuery.matches);
  document.documentElement.dataset.mode=dark?'dark':'light';
  byId('bloom').src=dark?'/spore-reversed.svg':'/spore-logo.svg';
  themeButton.querySelector('use').setAttribute('href',dark?'#i-sun':'#i-moon');
  themeButton.title=dark?'切换到白天模式':'切换到夜间模式';
  themeButton.setAttribute('aria-label',themeButton.title);
}
themeButton.onclick=()=>{
  const mode=document.documentElement.dataset.mode==='dark'?'light':'dark';
  remember('theme',mode);applyTheme(mode);
};
themeQuery.onchange=()=>applyTheme(recall('theme','auto'));
applyTheme(recall('theme','auto'));

const prefs=byId('settings'),editor=byId('editor'),form=byId('editForm');
const protocols=[['chat/completions','Chat Completions'],['responses','Responses'],['messages','Messages (Anthropic)']];
const protocolSuffix=/\/(chat\/completions|responses|messages)\/*$/;
function endpointProtocol(value){
  try{return new URL(value).pathname.match(protocolSuffix)?.[1];}catch{return null;}
}
const protocolFor=value=>endpointProtocol(value) || 'chat/completions';
let testing=false;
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
    const status=!p.enabled?'已停用':p.ready?'已配置':'待填写 API Key';
    const protocol=protocols.find(([path])=>path===protocolFor(p.endpoint))[1];
    append(details,'p',p.provider+' · '+protocol+' · '+status);details.title=p.endpoint;
    const result=append(details,'p','');result.setAttribute('role','status');
    const test=rowButton(row,'测试',()=>testModel(p,result));
    test.title='仅发送一次测试请求，不带对话和文件，可能计费';
    test.disabled=!p.enabled || !p.ready || !!active() || testing;
    if(p.enabled && p.ready)test.dataset.testModel=p.id;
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
async function testModel(p,result){
  if(testing || busy || active())return;
  const current=snapshot.models.find(m=>m.id===p.id);
  if(!current?.ready || !current.enabled || current.endpoint!==p.endpoint || current.model!==p.model)return settings();
  testing=true;
  for(const button of prefs.querySelectorAll('[data-test-model]'))button.disabled=true;
  result.dataset.phase='running';result.textContent='测试中…';
  try{
    await post('models/test',{ticket:snapshot.test_ticket,profile:p.id});
    result.dataset.phase='done';result.textContent='测试成功';
  }catch(e){
    result.dataset.phase='failed';result.textContent='测试失败：'+(e instanceof TypeError?'未收到本机服务回执':e.message);
  }finally{
    await refresh();testing=false;
    for(const button of prefs.querySelectorAll('[data-test-model]'))button.disabled=!!active();
  }
}
function field(label,key,value,type='text',wide=false,parent=byId('editFields')){
  const box=append(parent,'label','');if(wide)box.className='wide';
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
  set('saveItem','保存');
  set('editorTitle',title);set('editHelp',help);set('editError','');byId('editFields').replaceChildren();
  byId('removeItem').hidden=!remove;
  byId('removeItem').onclick=()=>{
    const project=remove.kind==='remove_project';
    if(window.confirm(project?'移除项目后会话仅供回看，磁盘文件不会删除。确认移除？':'删除该模型配置？已有对话不会被删除。'))saveChange(remove);
  };
}
let editorTicket,modelLookup;
function cancelLookup(){
  if(!modelLookup)return;
  modelLookup.abort();modelLookup=null;
  byId('saveItem').disabled=false;
}
function clearSecret(){
  cancelLookup();
  const key=form.elements.namedItem('api_key');if(key)key.value='';
}
function closeEditor(){clearSecret();editor.close();}
editor.oncancel=clearSecret;
editor.querySelector('[data-close]').onclick=closeEditor;
function openEditor(change){
  editorTicket=snapshot.ticket;
  form.onsubmit=e=>{
    e.preventDefault();if(busy || modelLookup)return;
    const payload=change();if(payload)saveChange(payload);
  };
  editor.showModal();
}
function editModel(p){
  beginEdit(p?'编辑模型':'添加模型','获取列表仅向所填服务发送 API Key，不发送对话。密钥仅保留在本机服务内存中，重启后需重新填写。',p && {kind:'remove_model',id:p.id});
  const endpoint=field('API 地址','endpoint',p?.endpoint || '','url',true);
  endpoint.placeholder='服务的基础地址或完整接口地址';endpoint.maxLength=1024;
  const key=field('API Key','api_key','','password',true);
  key.autocomplete='new-password';key.maxLength=4096;key.required=false;
  const protocol=field('API 协议','protocol',protocolFor(endpoint.value),protocols,true);
  const model=field('模型 ID','model',p?.model || '','text',true);
  model.placeholder='填写服务商提供的模型 ID';model.maxLength=192;
  const choices=field('选择对话模型','available','',[],true);
  const options=append(byId('editFields'),'div','');options.className='wide';options.id='modelOptions';
  const manual=rowButton(options,'手动填写模型 ID',()=>{cancelLookup();show('manual');model.focus();});
  const fetchList=rowButton(options,'获取模型列表',()=>{if(endpoint.reportValidity())discover();});
  const advanced=append(byId('editFields'),'details','');advanced.className='wide';
  append(advanced,'summary','高级设置');
  const fields=append(advanced,'div','');fields.className='fields';
  const name=field('显示名称','name',p && p.name!==p.model?p.name:'','text',false,fields);
  name.required=false;name.placeholder='默认使用模型 ID';
  const provider=field('服务商','provider',p?.provider || '','text',false,fields);
  provider.required=false;provider.placeholder='默认使用服务域名';
  const calls=field('请求上限','calls',p?.calls ?? 8,'number',false,fields);calls.min=1;calls.max=24;
  const output=field('输出 Token 上限','output',p?.output ?? 8192,'number',false,fields);
  output.min=1;output.max=snapshot.max_output;
  append(output.parentElement,'small','默认 8192，最多 '+output.max);
  const enabled=field('启用模型','enabled',p?.enabled ?? true,'checkbox',false,fields);
  const preferred=field('设为默认模型','preferred',p?p.id===snapshot.default:!snapshot.models.some(m=>m.enabled && m.ready && m.id===snapshot.default),'checkbox',false,fields);
  const clear=p?.has_key && field('清除本次填写的密钥','clearKey',false,'checkbox',true,fields);
  if(clear)clear.onchange=()=>{key.value='';key.disabled=clear.checked;invalidate();};

  let mode;
  function show(next){
    mode=next;
    model.parentElement.hidden=model.disabled=next!=='manual';
    choices.parentElement.hidden=choices.disabled=next!=='list';
    manual.hidden=next==='manual';fetchList.hidden=next!=='manual';
    set('saveItem',next==='initial'?'获取模型':'保存');
    set('editError','');
  }
  function invalidate(){
    cancelLookup();
    show(mode==='list'?'initial':mode);
    const same=p?.ready && endpoint.value.trim()===p.endpoint && protocol.value===protocolFor(p.endpoint) && model.value.trim()===p.model;
    key.placeholder=same?'已配置，留空保持不变':'粘贴 API Key（本机回环服务可留空）';
  }
  endpoint.oninput=()=>{
    key.value='';
    const path=endpointProtocol(endpoint.value);if(path)protocol.value=path;
    if(p && provider.value===p.provider)provider.value='';
    invalidate();
  };
  protocol.onchange=()=>{
    if(endpointProtocol(endpoint.value)){
      const url=new URL(endpoint.value);
      url.pathname=url.pathname.replace(protocolSuffix,'/'+protocol.value);
      endpoint.value=url.href;
    }
    if(mode==='list' && choices.value){model.value=choices.value;show('manual');}
    invalidate();
  };
  model.oninput=key.oninput=invalidate;
  function connection(list){
    const raw=endpoint.value.trim();
    let url;
    try{url=new URL(raw);}catch{set('editError','请填写完整 API 地址');return;}
    if(url.protocol==='http:' && url.hostname==='localhost')url.hostname='127.0.0.1';
    const local=url.protocol==='http:' && url.hostname==='127.0.0.1';
    if((!local && url.protocol!=='https:') || url.username || url.password || url.search || url.hash){
      set('editError','请填写不含密钥、查询参数或片段的 HTTPS 地址，或本机回环地址。');return;
    }
    // 保留完整接口地址；根地址或 /v1 等前缀默认走 Chat Completions。
    let target=raw;
    if(raw!==p?.endpoint || protocol.value!==protocolFor(raw)){
      const path=url.pathname.replace(/\/+$/,'') || '/v1';
      url.pathname=path.replace(protocolSuffix,'')+'/'+protocol.value;
      target=url.href;
    }
    const id=(mode==='list'?choices:model).value.trim();
    const secret=key.value.trim().replace(/^Bearer\s+/i,'');
    const keep=!list && p?.ready && target===p.endpoint && id===p.model;
    if(!secret && !local && !keep && (list || enabled.checked)){
      set('editError',list?'获取模型列表需要重新输入 API Key。':'请为此地址和模型填写 API Key。');key.focus();return;
    }
    return {target,secret,id,host:url.hostname};
  }
  async function discover(){
    const config=connection(true);if(!config || modelLookup || busy)return;
    modelLookup=new AbortController();const {signal}=modelLookup;
    byId('saveItem').disabled=true;set('saveItem','获取中…');set('editError','');
    try{
      const ids=JSON.parse(await post('models',{ticket:editorTicket,endpoint:config.target,api_key:config.secret},signal));
      if(signal.aborted)return;
      choices.replaceChildren();
      if(ids.length>1)choices.add(new Option('请选择模型',''));
      for(const id of ids)choices.add(new Option(id,id));
      if(ids.includes(model.value))choices.value=model.value;
      show('list');choices.focus();
    }catch(e){
      if(signal.aborted)return;
      show('manual');set('editError',e instanceof TypeError?'连接失败，可手动填写模型 ID。':e.message);
    }finally{
      if(!signal.aborted){modelLookup=null;byId('saveItem').disabled=false;}
    }
  }
  show(p?'manual':'initial');invalidate();
  openEditor(()=>{
    if(mode==='initial'){discover();return;}
    const config=connection(false);if(!config)return;
    const {target,secret,id,host}=config;
    return {kind:'save_model',preferred:preferred.checked,api_key:clear?.checked?'':secret || undefined,
      model:{id:p?.id || 0,name:name.value.trim() || id,provider:provider.value.trim() || host,
        model:id,endpoint:target,calls:+calls.value,output:+output.value,enabled:enabled.checked}};
  });
  (p?key:endpoint).focus();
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
      closeEditor();prefs.close();busy=false;return switchChat('',snapshot.projects.find(p=>p.path===change.path).id);
    }
    await post('control',{action:'manage',ticket:editorTicket,change});
    closeEditor();await refresh();busy=false;
    if(change.kind==='save_model' && !chatId && (change.preferred || !profile()?.ready))startSelection(null);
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
