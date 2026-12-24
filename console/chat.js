'use strict';

// 只使用本地 SVG 和文本节点。会话内容和模型输出始终当作不可信文本处理。
function icon(parent, name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('class','icon');
  svg.setAttribute('aria-hidden','true');
  const use = document.createElementNS(svg.namespaceURI,'use');
  use.setAttribute('href','#i-' + name);
  svg.append(use);
  parent.append(svg);
  return svg;
}
function action(parent, name, label, handler) {
  const b = append(parent,'button','');
  b.title = label;
  b.setAttribute('aria-label',label);
  b.className = 'square';
  icon(b,name);
  b.onclick = handler;
  return b;
}
// Markdown 子集：禁止原始 HTML、外链加载和可执行内容。
function inline(parent, text) {
  for (const token of text.split(/(`[^`\n]+`|\*\*[^*\n]+\*\*)/g)) {
    if (token.length > 2 && token.startsWith('`') && token.endsWith('`')) append(parent,'code',token.slice(1,-1));
    else if (token.length > 4 && token.startsWith('**') && token.endsWith('**')) append(parent,'strong',token.slice(2,-2));
    else parent.append(token);
  }
}
function copyButton(parent, text) {
  const button = action(parent,'copy','复制',async () => {
    try {
      await navigator.clipboard.writeText(text);
      button.replaceChildren(); icon(button,'check');
      setTimeout(() => {button.replaceChildren();icon(button,'copy');},1400);
    } catch { problem('复制失败，请选中文本手动复制。'); }
  });
}
function markdown(parent, text) {
  let list, code;
  for (const line of text.replaceAll('\r\n','\n').split('\n')) {
    if (line.startsWith('```')) {
      list = null;
      if (code) { code = null; continue; }
      const box = append(parent,'div',''); box.className = 'codeBox';
      const bar = append(box,'div',line.slice(3).trim() || '代码'); bar.className = 'line';
      code = append(append(box,'pre',''),'code','');
      const content = code;
      action(bar,'copy','复制代码',async () => {
        try { await navigator.clipboard.writeText(content.textContent); }
        catch { problem('复制失败，请手动复制。'); }
      });
    } else if (code) code.append(line + '\n');
    else {
      const item = line.match(/^\s*([-*]|\d+\.)\s+(.+)/);
      if (item) {
        const tag = item[1].endsWith('.') ? 'ol' : 'ul';
        if (list?.localName !== tag) list = append(parent,tag,'');
        inline(append(list,'li',''),item[2]); continue;
      }
      list = null;
      const heading = line.match(/^(#{1,4})\s+(.+)/);
      const tag = heading ? 'h'+Math.min(4,heading[1].length+1) : line.startsWith('> ') ? 'blockquote' : 'p';
      if (line.trim()) inline(append(parent,tag,''),heading?.[2] ?? (tag === 'blockquote' ? line.slice(2) : line));
    }
  }
}

const goal=byId('goal'), menu=byId('menu');
let snapshot, listing, limits, attachments=[], busy=false, reading=false;
let chatId=/^#[a-f0-9]{32}$/.test(location.hash) ? location.hash.slice(1) : '';
let modelId=0, projectId='', jumpTo='', connectionLost=false;
const active=()=>snapshot?.run && !snapshot.run.outcome ? snapshot.run : null;
const project=()=>snapshot?.projects.find(p=>p.id===projectId);
const profile=()=>snapshot?.models.find(p=>p.id===modelId && p.enabled);
const expanded=new Set();
const bytes=text=>new TextEncoder().encode(text).length;
function problem(message=''){set('notice',message);}
function controls(){
  const run=active(), here=run && run.chat===chatId;
  const blocked=busy || reading || !listing || connectionLost;
  byId('preview').hidden=!!here;
  byId('preview').disabled=blocked || !!run || !goal.value.trim();
  byId('stop').hidden=!here; byId('stop').disabled=busy || !!run?.stopping;
  byId('attach').disabled=blocked;
  byId('model').disabled=blocked || !!here;
  byId('openTools').disabled=blocked || !!here;
  goal.readOnly=busy;
  const m=profile();
  set('modelLabel',m?.name || '选择模型');
  set('sendInfo',m?.ready && !m.local && !here?'发送至 '+new URL(m.endpoint).host+' · 可能计费':'');
  const deep=limits?.mode==='deep';
  byId('openTools').classList.toggle('deep',deep);
  byId('openTools').title=deep?'工具设置 · 深度任务':'工具设置 · 日常对话';
  set('toolLabel',deep?'深度任务':limits?.tools.length ? '工具 · '+limits.tools.length : '工具');
  set('connection',connectionLost?'本机服务连接中断，请刷新页面。':snapshot?.save_error?'当前回答未能保存，请检查本机磁盘。':
    projectId && !project()?'项目已移除，此会话仅供回看。':run && !here?'另一会话正在执行。':'');
}
function grants(){
  const p=project(),m=profile();
  const sources=snapshot.profiles.filter(b=>b.workspace===p?.path);
  const grant=(p && sources.length?sources:snapshot.profiles).find(b=>b.model===m?.model && b.endpoint===m?.endpoint);
  return {tools:(p?.tools || []).filter(t=>!sources.length || grant?.tools.includes(t)),
    calls:Math.min(m?.calls || 1,grant?.calls || 24),output:Math.min(m?.output || 1,grant?.output || snapshot.max_output),unavailable:sources.length && !grant};
}
function choose(id,prior){
  modelId=id;
  const g=grants();
  limits={calls:Math.min(g.calls,prior?.calls ?? g.calls),output:Math.min(g.output,prior?.output ?? g.output),
    tools:g.tools.filter(t=>!prior?.tools || prior.tools.includes(t)),parallel:prior?.parallel || 4,reviewers:0,
    mode:'daily',read_kib:prior?.read_kib ?? 4};
  problem();controls();
}
// 旧版连接测试创建了普通会话。只识别该测试的固定首轮，不改写历史或用户手动收紧的其他会话。
function legacyTest(chat){
  const first=chat?.turns[0],s=first?.settings;
  return first?.goal==='请仅回复 OK' && !chat.project && !first.attachments.length &&
    s?.calls===1 && s.output<=16 && s.parallel==null && s.read_kib==null && s.tools?.length===0;
}
function startSelection(chat){
  if(chat)projectId=chat.project;
  if(projectId)expanded.add(projectId);
  const models=snapshot.models.filter(m=>m.enabled);
  const preferred= [project()?.model,snapshot.default].find(id=>models.some(m=>m.id===id));
  let prior=chat?.turns.at(-1)?.settings;
  if(legacyTest(chat) && prior.calls===1 && prior.output===chat.turns[0].settings.output){
    prior={...prior,calls:null,output:null};
  }
  choose(chat?.profile ?? models.find(m=>m.id===preferred && m.ready)?.id ?? models.find(m=>m.ready)?.id ?? 0,prior);
}
// 跟随模型额度时采用新上限；在工具面板主动收紧的额度仍然保留。
function reselect(id,previous){
  choose(id,{...limits,calls:limits.calls===previous.calls?null:limits.calls,
    output:limits.output===previous.output?null:limits.output});
}
function rowButton(parent,label,handler,name){
  const b=append(parent,'button','');b.type='button';b.onclick=handler;
  if(name)icon(b,name);append(b,'span',label);return b;
}
function popup(anchor,fill){
  if(menu.matches(':popover-open'))menu.hidePopover();
  menu.replaceChildren();
  fill((label,run,name)=>rowButton(menu,label,()=>{menu.hidePopover();run();},name));
  const r=anchor.getBoundingClientRect();menu.showPopover();
  menu.style.left=Math.max(8,Math.min(innerWidth-menu.offsetWidth-8,anchor.id==='model'?r.right-menu.offsetWidth:r.left))+'px';
  const above=r.top>innerHeight-r.bottom;
  menu.style.maxHeight=Math.max(95,Math.min(380,(above?r.top:innerHeight-r.bottom)-18))+'px';
  menu.style.top=(above?r.top-menu.offsetHeight-8:r.bottom+8)+'px';
}
byId('model').onclick=()=>popup(byId('model'),add=>{
  const rows=snapshot.models.filter(m=>m.enabled);
  if(rows.length)append(menu,'h3','选择模型');
  for(const m of rows){
    const b=add(m.name,()=>{
      if(m.ready)reselect(m.id,grants());
      else{settings();editModel(m);}
    });
    b.title=m.model+' · '+m.endpoint;
    append(b,'small',m.ready?m.provider:'待配置');
    if(m.id===modelId)icon(b,'check');
  }
  add('添加模型',()=>{settings();editModel();},'plus');
  add('管理模型',()=>settings(),'gear');
});
byId('attach').onclick=()=>popup(byId('attach'),add=>{
  add('添加文本文件',()=>byId('upload').click(),'attach');
  add('添加项目目录',()=>editProject(),'folder');
  add('选择项目',()=>settings('folders'),'layers');
});
function renderFiles() {
  byId('files').replaceChildren();
  attachments.forEach(({name},i) => {
    const button = append(byId('files'),'button',name);
    icon(button,'x'); button.setAttribute('aria-label','移除附件 '+name);
    button.onclick = () => { if (!busy && !reading) { attachments.splice(i,1); renderFiles(); } };
  });
}
function clearFiles() { attachments = []; renderFiles(); }
byId('upload').onchange = async event => {
  const files = Array.from(event.target.files);
  event.target.value = '';
  if (!files.length || busy || reading) return;
  reading = true; controls();
  try {
    const size = attachments.reduce((sum,f) => sum+bytes(f.text),0) + files.reduce((sum,f) => sum+f.size,0);
    if (attachments.length+files.length > 3 || size > 16384) return problem('最多 3 个文本附件，总计不超过 16 KiB。');
    const decoder = new TextDecoder('utf-8',{fatal:true});
    const added = await Promise.all(files.map(async file => ({name:file.name,text:decoder.decode(await file.arrayBuffer())})));
    if (added.some(f => !f.text || f.text.includes('\0'))) return problem('请选择非空 UTF-8 文本。');
    attachments.push(...added); renderFiles(); problem();
  } catch { problem('读取失败，请选择 UTF-8 文本文件。'); }
  finally { reading = false; controls(); }
};

function modeHelp(){
  set('modeHelp',byId('runMode').value==='deep'
    ? '仅本轮启用。主任务至少需要 3 次请求，分阶段复用证据，最后一次只回答。连续截断最多重试 2 次，接力和重试都计入本轮预算。'
    : '不自动接力。每次输出被截断后只重试 1 次，计入本轮请求上限。');
}
byId('runMode').onchange=modeHelp;
byId('openTools').onclick=()=>{
  const p=profile();if(!p)return settings();
  set('settingsScope',p.name+' · '+(project()?.name || '普通会话'));
  const g=grants();
  const box=byId('grants');box.replaceChildren();
  byId('runMode').value=limits.mode;modeHelp();
  byId('pageField').hidden=!g.tools.includes('read_text');
  byId('readKiB').value=limits.read_kib;
  byId('readKiB').disabled=!limits.tools.includes('read_text');
  if(!g.tools.length)box.textContent='当前没有已授权的目录工具。';
  for(const t of g.tools){
    const label=append(box,'label','');const input=append(label,'input','');input.type='checkbox';input.value=t;
    input.checked=limits.tools.includes(t);label.append(t==='find'?'查找资料':'读取文本');
    if(t==='read_text')input.onchange=()=>{byId('readKiB').disabled=!input.checked;};
  }
  byId('maxCalls').max=g.calls;byId('maxOutput').max=g.output;
  byId('maxCalls').value=limits.calls;byId('maxOutput').value=limits.output;
  byId('parallel').value=limits.parallel;byId('reviewers').value=limits.reviewers;
  set('settingsError','');byId('toolSettings').showModal();
};
byId('save').onclick = () => {
  if (profile()) {
    for (const field of document.querySelectorAll('#limits input')) if (!field.reportValidity()) return;
    const calls = +byId('maxCalls').value, reviewers = +byId('reviewers').value;
    const mode=byId('runMode').value;
    if ((reviewers || mode==='deep') && calls < reviewers+3) return set('settingsError','请为主任务保留至少三次请求。');
    limits = {mode,read_kib:+byId('readKiB').value,calls,reviewers,output:+byId('maxOutput').value,parallel:+byId('parallel').value,
      tools:Array.from(document.querySelectorAll('#grants :checked'),box => box.value)};
  }
  byId('toolSettings').close(); controls();
};
for (const button of document.querySelectorAll('[data-close]')) button.onclick = () => byId(button.dataset.close).close();
function eventRow(parent, name, phase, note) {
  const row = append(parent,'div',''); row.className = 'event';
  append(row,'b',name);
  append(row,'span',phases[phase] || phase).dataset.phase = phase;
  append(row,'small',note);
}
function toolList(parent, state) {
  if (!state?.tool_calls) return append(parent,'p','暂无工具调用');
  if (state.tool_calls > state.tools.length) append(parent,'p','仅显示最近 '+state.tools.length+' 次');
  for (const t of state.tools) eventRow(parent,t.name,t.status,'#'+t.agent+' · 第 '+t.round+' 轮 · '+clock(t.started));
}
function turnStatus(turn) {
  if (turn?.outcome?.Err === 'Cancelled') return 'cancelled';
  if (turn?.outcome) return turn.outcome.Err ? 'failed' : 'done';
  return snapshot.run?.stopping ? 'closing' : turn?.state?.rows.find(r => !r.parent)?.phase || 'running';
}
function showStats(turn) {
  const state = turn?.state, phase = turnStatus(turn);
  const turns = listing.chat?.turns || [];
  set('runInfo',turn ? '第 '+turns.length+' 轮' : '当前会话');
  set('phase',turn ? phases[phase] : '等待消息'); byId('phase').dataset.phase = turn ? phase : '';
  const calls = state?.rows.reduce((n,r) => n+r.calls,0);
  set('calls',calls ?? '–'); set('toolCount',state?.tool_calls ?? '–');
  set('tokens',state?.reported ? state.tokens.toLocaleString() : '–');
  set('duration',state ? (state.elapsed/1000).toFixed(1)+' s' : '–');
  const flight = state?.rows.filter(r => r.phase === 'model').length;
  const missing = state ? Math.max(0,calls-state.reported-flight) : 0;
  set('recovery',state?.handoffs || state?.truncation_retries ?
    '任务接力 '+(state.handoffs || 0)+' 次 · 截断重试 '+(state.truncation_retries || 0)+' 次' : '');
  set('receipts',!state ? '发送后显示本轮用量。' :
    '在途 '+flight+' · 已回执 '+state.reported+' · 未回执 '+missing+(missing?'（不代表免费）':''));
  const total = turns.slice(0,-1).reduce((n,t) => n+(t.state?.tokens || 0),0) + (state?.tokens || 0);
  set('totalUsage',turn ? '本会话累计已确认 '+total.toLocaleString()+' Token' : '');
  const tree = byId('tree'); tree.replaceChildren();
  for (const row of state?.rows || []) eventRow(tree,(row.parent?'↳ 子':'主')+' Agent #'+row.id,row.phase,row.calls+' 次请求');
  byId('tools').replaceChildren(); toolList(byId('tools'),state);
}
function drawTurn(node, turn) {
  const expanded = node.querySelector('details')?.open;
  node.replaceChildren(); node.className = 'turn'; node.id='turn-'+turn.id;
  const question = append(node,'div',turn.goal); question.className = 'question';
  for (const name of turn.attachments) append(question,'small','附件 · '+name);
  const bar = append(node,'div',''); bar.className = 'brandLine';
  bar.append(document.querySelector('#sidebar .brand').cloneNode(true));
  append(bar,'b','Spore'); append(bar,'small',turn.model+(turn.settings?.mode==='deep'?' · 深度任务':''));
  append(bar,'time',new Date(turn.time*1000).toLocaleTimeString('zh-CN',{hour:'2-digit',minute:'2-digit'}));
  const reply = append(node,'div',''); reply.className = 'reply';
  if (turn.state?.tool_calls) {
    const details = append(reply,'details',''); details.className = 'activity'; details.open = !!expanded;
    append(details,'summary',turn.state.tool_calls+' 次工具调用'); toolList(details,turn.state);
  }
  if (!turn.outcome) append(reply,'span',phases[turnStatus(turn)]+'…').className = 'wait';
  else if (turn.outcome.Err) {
    const error = turn.outcome.Err;
    let message = error === 'Cancelled' ? '已停止。' : '本轮未完成：'+error;
    if(error.includes('MaxOutputTokens')){
      const limit=turn.settings?.output;
      message=legacyTest(listing.chat) && limit===listing.chat.turns[0].settings.output
        ? '这轮沿用了旧连接测试的 '+limit+' Token 上限，回答被截断。请重新发送消息。'
        : '回答达到输出 Token 上限，未能完整生成。请在「工具」或「模型管理 → 编辑 → 高级设置」调高上限，或让模型简短回答。';
    }else if(error==='OutputLimit')message='回答超过本机长度限制，请让模型分段回答。';
    append(reply,'div',message+(turn.profile?' 已发出的请求仍可能计费。':'')).className='alert';
  } else {
    markdown(reply,turn.outcome.Ok); copyButton(bar,turn.outcome.Ok);
  }
}
function showMessages(changed) {
  const chat = listing.chat, log = byId('messages');
  const last = chat?.turns.at(-1);
  const turn = last && snapshot.run?.turn === last.id ? {...last,...snapshot.run} : last;
  const pin = changed || log.scrollHeight-log.scrollTop-log.clientHeight < 64;
  if (changed) {
    log.replaceChildren(); log.hidden = !chat;
    byId('work').classList.toggle('start',!chat);
    byId('intro').hidden = !!chat;
    for (const t of chat?.turns || []) drawTurn(append(log,'article',''),t === last ? turn : t);
  } else if (turn && !last.outcome) drawTurn(log.lastElementChild,turn);
  if (pin) log.scrollTop = log.scrollHeight;
  showStats(turn);
}

function remember(key,value){try{localStorage.setItem('spore.'+key,JSON.stringify(value));}catch{problem('浏览器不允许保存偏好。');}}
function recall(key,fallback){try{return JSON.parse(localStorage.getItem('spore.'+key)) ?? fallback;}catch{return fallback;}}
const narrow=matchMedia('(max-width:760px)'),floating=matchMedia('(max-width:1050px)');
function drawers(left,right){
  const overlay=(narrow.matches && left) || (floating.matches && right);
  byId('sidebar').hidden=!left;byId('rail').hidden=left || narrow.matches;
  byId('stats').hidden=!right;byId('toggleStats').setAttribute('aria-expanded',String(right));
  byId('shade').hidden=!overlay;byId('main').inert=overlay;
  for(const id of ['sidebar','rail'])byId(id).inert=right && floating.matches;
}
function closeOverlays(){drawers(!narrow.matches && !byId('sidebar').hidden,!floating.matches && !byId('stats').hidden);}
function side(open){if(!narrow.matches)remember('collapsed',!open);drawers(open,!floating.matches && !byId('stats').hidden);}
byId('collapse').onclick=()=>side(false);
byId('expand').onclick=byId('phoneExpand').onclick=()=>side(true);
byId('toggleStats').onclick=()=>drawers(!byId('sidebar').hidden,byId('stats').hidden);
byId('closeStats').onclick=()=>drawers(!byId('sidebar').hidden,false);
byId('shade').onclick=closeOverlays;
document.addEventListener('keydown',e=>{
  if(document.querySelector('dialog[open]'))return;
  if(e.key==='Escape')closeOverlays();
  if((e.ctrlKey || e.metaKey) && e.key.toLowerCase()==='k'){e.preventDefault();openSearch();}
});
narrow.onchange=floating.onchange=()=>drawers(!narrow.matches && !recall('collapsed',false),false);
narrow.onchange();
function thread(parent,c){
  const row=append(parent,'div','');row.className='thread'+(chatId===c.id?' active':'');
  const open=rowButton(row,c.title,()=>switchChat(c.id,c.project),'chat');open.title=c.title;
  if(active()?.chat===c.id)append(open,'i','').className='running';
  action(row,'trash','删除会话',()=>review('删除会话？',c.title,'共 '+c.count+' 轮。','删除后无法恢复。','删除会话',
    {action:'delete',chat:c.id,ticket:snapshot.ticket})).disabled=active()?.chat===c.id;
}
function historyList(){
  const nav=byId('projects'),recent=byId('history');nav.replaceChildren();recent.replaceChildren();
  for(const p of snapshot.projects){
    const group=append(nav,'div',''),row=append(group,'div','');row.className='thread folder'+(projectId===p.id?' active':'');
    const show=expanded.has(p.id);
    const b=rowButton(row,p.name,()=>{
      if(show)expanded.delete(p.id);else expanded.add(p.id);historyList();
    },'folder');b.title=p.path;b.setAttribute('aria-expanded',String(show));icon(b,'chevron');
    action(row,'gear','项目设置 · '+p.name,()=>editProject(p));
    if(show){
      const sub=append(group,'div','');sub.className='sub';
      rowButton(sub,'新建会话',()=>switchChat('',p.id),'plus').className='inProject';
      for(const c of listing.list)if(c.project===p.id)thread(sub,c);
    }
  }
  if(!nav.children.length)rowButton(nav,'打开目录',()=>editProject(),'folder').className='newFolder';
  for(const c of listing.list)if(!snapshot.projects.some(p=>p.id===c.project))thread(recent,c);
  if(!recent.children.length)append(recent,'p','暂无会话');
  const title=listing.list.find(c=>c.id===chatId)?.title || '新会话';
  set('title',(projectId?(project()?.name || '已移除项目')+' / ':'')+title);
}
function resetChat(id='',project=''){
  chatId=id;projectId=project;listing=null;
  history.replaceState(null,'',id?'#'+id:location.pathname);
  goal.value='';clearFiles();problem();byId('messages').replaceChildren();
  closeOverlays();controls();
}
async function switchChat(id='',project='',turn=''){
  if(busy || reading)return;
  if(!id || id!==chatId){
    if((goal.value || attachments.length) && !window.confirm('切换后将清除未发送的草稿和附件，继续吗？'))return;
    resetChat(id,project);
  }
  closeOverlays();jumpTo=turn;await refresh();if(!turn)goal.focus();
}
byId('new').onclick=byId('railNew').onclick=()=>switchChat();
const headers={'X-Spore':'1'};
let timer,controller,reviewDraft;
async function refresh(){
  clearTimeout(timer);controller?.abort();controller=new AbortController();const signal=controller.signal;
  const get=async path=>{
    const r=await fetch('/api/'+path,{headers,signal,redirect:'error',cache:'no-store'});
    if(!r.ok)throw new Error();return r.json();
  };
  try{
    const data=await get('state');if(signal.aborted)return;
    const init=!listing,changed=init || data.revision!==listing.revision;
    const next=changed?await get('chats/'+chatId):listing;
    if(signal.aborted)return;
    if(next.revision!==data.revision)return refresh();
    if(reviewDraft && reviewDraft.ticket!==data.ticket){byId('review').close();problem('会话有更新，请重新确认。');}
    if(chatId && !next.chat){resetChat();return refresh();}
    const previous=!init && snapshot.ticket!==data.ticket ? grants() : null;
    snapshot=data;listing=next;connectionLost=false;
    if(init)startSelection(next.chat);
    else if(previous)reselect(modelId || data.default,previous);
    if(changed)historyList();
    showMessages(changed);showMemory(data.memory);
    if(jumpTo){
      const node=byId('turn-'+jumpTo);jumpTo='';node?.scrollIntoView({block:'center'});
      node?.classList.add('located');setTimeout(()=>node?.classList.remove('located'),1800);
    }
  }catch(e){if(!signal.aborted){connectionLost=true;set('sampleTime','读数已过期');console.error(e.name);}}
  finally{if(!signal.aborted){controls();timer=setTimeout(refresh,active()?500:3000);}}
}
async function post(path,payload,signal){
  const res=await fetch('/api/'+path,{method:'POST',headers:{...headers,'Content-Type':'application/json'},body:JSON.stringify(payload),redirect:'error',signal});
  const text=await res.text();if(!res.ok)throw new Error(text || '操作未完成');return text;
}
function review(title,message,scope,warning,label,payload){
  reviewDraft=payload;set('reviewTitle',title);set('reviewGoal',message);set('reviewScope',scope);
  set('warning',warning);set('confirm',label);byId('review').showModal();
}
byId('review').onclose=()=>{reviewDraft=null;};
byId('preview').onclick=()=>{
  if(byId('preview').disabled || active())return;
  const text=goal.value.trim(),p=profile();
  if(!p?.ready){
    settings();
    if(p)editModel(p);
    else if(!snapshot.models.length)editModel();
    else set('manageError','请添加模型，或编辑已有模型并填写 API Key。');
    return;
  }
  if(bytes(text)>8192)return problem('消息超过 8192 字节，请缩短。');
  if(projectId && !project())return problem('项目已移除，请新建会话。');
  if(grants().unavailable)return problem('该目录绑定了其他模型，请切换至已授权的模型。');
  const last=listing.chat?.turns.at(-1);
  const transfer=!!last && (last.endpoint!==p.endpoint || last.model!==p.model);
  const payload={goal:text,confirmed:true,ticket:snapshot.ticket,profile:p.id,files:!!projectId,chat:chatId || null,
    attachments:[...attachments],settings:{...limits,project:projectId,transfer}};
  if(!transfer && !attachments.length && !limits.tools.length && limits.mode==='daily' && !limits.reviewers){
    return execute(payload);
  }
  const scope=[p.model+' · '+p.endpoint,project()?'只读目录：'+project().path:'不读取目录',
    limits.mode==='deep'?'深度任务 · 本轮自动接力，连续截断最多重试 2 次':'日常对话 · 不接力，连续截断最多重试 1 次',
    '工具：'+(limits.tools.join('、') || '无')+(limits.tools.includes('read_text')?' · 每页 '+limits.read_kib+' KiB':'')+' · 并发 '+limits.parallel+' · 复核 '+(limits.reviewers || '关闭'),
    '本轮最多 '+limits.calls+' 次请求（含重试和复核），每次输出最多 '+limits.output+' Token',
    '附带近 '+(listing.chat?.context || 0)+' 轮问答，不附历史文件原文。'];
  if(attachments.length)scope.push('本轮附件：'+attachments.map(f=>f.name+'（'+bytes(f.text)+' 字节）').join('、'));
  review(transfer?'确认更换模型并发送历史？':'确认发送',text,scope.join('\n'),
    (transfer?'此前使用 '+last.model+' · '+last.endpoint+'。历史问答将发给新模型。\n':'')+
    (p.local?'消息和所选资料将发送到本机回环服务。':'消息、历史、附件和工具结果将发送至模型服务，可能计费。请确认允许外发。'),
    transfer?'同意转发并发送':'确认发送',payload);
};
async function execute(payload){
  if(busy || !payload || (payload.ticket && payload.ticket!==snapshot.ticket))return;
  busy=true;problem();controls();
  try{
    const result=await post(payload.action?'control':'run',payload);
    if(!payload.action)resetChat(result);
    else if((payload.action==='delete' && payload.chat===chatId) || payload.action==='clear')resetChat();
  }catch(e){problem(e instanceof TypeError?'操作回执未知，请先核对会话，勿重复发送。':e.message);}
  finally{await refresh();busy=false;controls();if(!narrow.matches && !payload.action)goal.focus();}
}
byId('stop').onclick=()=>{const r=active();if(r?.chat===chatId)execute({action:'stop',turn:r.turn});};
byId('confirm').onclick=()=>{const payload=reviewDraft;reviewDraft=null;byId('review').close();execute(payload);};
goal.oninput=()=>{problem();controls();};
goal.onkeydown=e=>{
  if(e.key==='Enter' && !e.isComposing && e.keyCode!==229 && !e.shiftKey){e.preventDefault();if(!e.repeat)byId('preview').click();}
};
