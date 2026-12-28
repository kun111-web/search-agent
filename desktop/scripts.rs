pub const INSTALL: &str = include_str!("../src/probe/install.js");
pub const REFRESH: &str = include_str!("../src/probe/refresh.js");
pub const EXTRACT: &str = include_str!("../src/probe/extract.js");
pub const DRAIN: &str = r#"(() => {
  const p=window.__searchAgentLiveProbe;
  if (!p || p.version!==4 || typeof p.drain !== 'function') return null;
  const raw=p.drain();
  if(!Array.isArray(raw)) return [];
  return raw.slice(0,400).filter(i=>i && typeof i.text==='string' && i.text.length<=4000)
    .map(i=>({text:i.text,time:String(i.time||'').slice(0,96),ts:Number(i.ts)||0,seq:Number(i.seq)||0}));
})()"#;
pub const REMOVE: &str = r#"(()=>{const p=window.__searchAgentLiveProbe;try{p?.dispose?.()}finally{delete window.__searchAgentLiveProbe}})()"#;
