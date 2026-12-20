//! Local-only dependencies for headless WebView functional runs.
//! Default builds do not link this module.
use crate::contracts::{AppError, ErrorCode};
use std::path::{Component, PathBuf};

fn root() -> Option<PathBuf> {
    if std::env::var("RESEARCHOS_TEST_SECRETS").as_deref() != Ok("1") {
        return None;
    }
    let dir = PathBuf::from(std::env::var_os("RESEARCHOS_ISOLATED_ROOT")?);
    if !dir.is_absolute() {
        return None;
    }
    dir.canonicalize().ok()
}
pub fn port() -> Option<u16> {
    root()?;
    std::env::var("RESEARCHOS_QA_PORT")
        .ok()?
        .parse()
        .ok()
        .filter(|p| *p != 0)
}
pub fn pick(key: &str) -> Result<Vec<PathBuf>, AppError> {
    let invalid = || AppError::new(ErrorCode::InvalidArgument, "Invalid local fixture path");
    let base = root().ok_or_else(invalid)?;
    let Ok(data) = std::fs::read(base.join("qa-picks.json")) else {
        return Ok(Vec::new());
    };
    let config: serde_json::Value = serde_json::from_slice(&data).map_err(|_| invalid())?;
    let Some(item) = config[key].as_str() else {
        return Ok(Vec::new());
    };
    let path = PathBuf::from(item);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid());
    }
    let picked = base.join(path);
    let parent = if key == "save" && !picked.exists() {
        picked.parent().ok_or_else(invalid)?
    } else {
        &picked
    };
    if !parent
        .canonicalize()
        .map_err(|_| invalid())?
        .starts_with(&base)
    {
        return Err(invalid());
    }
    Ok(vec![picked])
}

#[cfg(debug_assertions)]
pub fn pipe_enabled() -> bool {
    port().is_some() && std::env::var("RESEARCHOS_QA_PIPE").as_deref() == Ok("1")
}
#[cfg(debug_assertions)]
pub fn pipe(app: tauri::AppHandle) {
    use std::io::{BufRead, Write};
    use tauri::{Emitter, Listener, Manager};
    app.listen_any("researchos:qa:reply", move |e| {
        if let Ok(data) = serde_json::from_str::<serde_json::Value>(e.payload()) {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "QA\t{data}");
            let _ = out.flush();
        }
    });
    std::thread::spawn(move || {
        for raw in std::io::stdin()
            .lock()
            .lines()
            .map_while(std::result::Result::ok)
        {
            let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            if data["command"] == "$close" {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.close();
                }
                break;
            }
            let _ = app.emit("researchos:qa:request", data);
        }
    });
}
#[cfg(debug_assertions)]
pub const BRIDGE: &str = r#"
;(() => {
  if(window!==window.top || !['http://tauri.localhost','https://tauri.localhost','tauri://localhost'].includes(location.origin))return
  const start=async()=>{
    const api=window.__TAURI_INTERNALS__
    const app=window.researchos
    if(!api||typeof app?.invoke!=='function'){setTimeout(start,100);return}
    const reply=payload=>api.invoke('plugin:event|emit',{event:'researchos:qa:reply',payload})
    const flush=[]
    let prompt=null
    app.on('app.flush',e=>flush.push(e.reason))
    app.on('plugins.prompt.request',e=>{if(e.pluginId==='r05-lab')prompt=e.requestId})
    const handler=api.transformCallback(async e=>{
      const {id,command,value}=e.payload
      try{
        const result=command==='$flush'?flush:command==='$prompt'?prompt:await app.invoke(command,value)
        await reply({id,result})
      }catch(err){await reply({id,error:String(err)})}
    })
    await api.invoke('plugin:event|listen',{event:'researchos:qa:request',target:{kind:'Any'},handler})
    await reply({id:0,ready:true})
  }
  setTimeout(start,100)
})()
"#;
