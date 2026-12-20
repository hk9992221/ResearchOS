use super::common::*;
const TREE:&str="WITH RECURSIVE subtree(id) AS (SELECT id FROM paper_folders WHERE id=? UNION SELECT f.id FROM paper_folders f JOIN subtree s ON f.parent_id=s.id)";
pub(super) fn require(c: &Connection, id: &str) -> Result<(String, Option<String>)> {
    c.query_row(
        "SELECT name,parent_id FROM paper_folders WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| absent("文献文件夹不存在"))
}
pub(super) fn name(s: &str) -> Result<&str> {
    let n = s.trim();
    if matches!(n, "" | "." | "..") || n.chars().any(char::is_control) || n.chars().count() > 255 {
        return Err(invalid("无效的文件夹名称", "name"));
    }
    Ok(n)
}
fn sibling(c: &Connection, p: Option<&str>, name: &str) -> Result<Option<String>> {
    if let Some(parent) = p {
        require(c, parent)?;
    }
    c.query_row(
        "SELECT id FROM paper_folders WHERE parent_id IS ? AND name_key=?",
        params![p, name.to_lowercase()],
        |r| r.get(0),
    )
    .optional()
    .map_err(db)
}
pub(super) fn ensure(c: &Connection, p: Option<&str>, n: &str, reuse: bool) -> Result<String> {
    let n = name(n)?;
    if let Some(id) = sibling(c, p, n)? {
        if reuse {
            return Ok(id);
        }
        return Err(conflict("同名文件夹已存在"));
    }
    let id = new_id();
    c.execute(
        "INSERT INTO paper_folders(id,parent_id,name,name_key) VALUES(?,?,?,?)",
        params![id, p, n, n.to_lowercase()],
    )
    .map_err(db)?;
    Ok(id)
}
fn list(c: &Connection) -> Result<Vec<Value>> {
    rows(c,"WITH RECURSIVE contents(folder_id,paper_id) AS (
        SELECT i.folder_id,COALESCE(v.primary_id,i.paper_id) FROM paper_folder_items i LEFT JOIN paper_versions v ON i.paper_id=v.paper_id
        UNION SELECT f.parent_id,c.paper_id FROM contents c JOIN paper_folders f ON c.folder_id=f.id WHERE f.parent_id IS NOT NULL)
        SELECT f.id,f.parent_id,f.name,count(DISTINCT c.paper_id) FROM paper_folders f LEFT JOIN contents c ON c.folder_id=f.id GROUP BY f.id ORDER BY f.name_key,f.id",[],|r|
        Ok(json!({"id":r.get::<_,String>(0)?,"parentId":r.get::<_,Option<String>>(1)?,"name":r.get::<_,String>(2)?,"count":r.get::<_,i64>(3)?})))
}
/// Include physical links and descendants in the confirmation digest.
pub(super) fn preview(l: &Literature, m: &Args) -> Result {
    reject_unknown(m, &["projectId", "previewDeleteId"], "folder preview")?;
    let project = required_id(m, "projectId")?;
    let id = required_id(m, "previewDeleteId")?;
    l.require_active(&project)?;
    l.project_handle(&project)?
        .with_app(|c| tx(c, |c| deletion_impact(c, &project, &id)))
}
fn deletion_impact(c: &Connection, project: &str, id: &str) -> Result {
    let (name, _) = require(c, id)?;
    let folders=rows(c,&format!("{TREE} SELECT f.id,f.parent_id,f.name FROM subtree JOIN paper_folders f ON f.id=subtree.id ORDER BY f.id"),[id],|r|Ok(json!([r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?])))?;
    let links=rows(c,&format!("{TREE} SELECT folder_id,paper_id FROM paper_folder_items WHERE folder_id IN (SELECT id FROM subtree) ORDER BY folder_id,paper_id"),[id],|r|Ok(json!([r.get::<_,String>(0)?,r.get::<_,String>(1)?])))?;
    let hash =
        crate::storage::sha256::hex_digest(json!([project, folders, links]).to_string().as_bytes());
    Ok(
        json!({"folder_id":id,"name":name,"folder_count":folders.len(),"links":links.len(),"hash":hash}),
    )
}
pub(super) fn dispatch(l: &Literature, ch: &str, m: &Args, actor: &str) -> Result {
    let p = &required_id(m, "projectId")?;
    if ch == "literature.folders.list" {
        reject_unknown(m, &["projectId"], ch)?;
        return l.project_handle(p)?.with_app(|c| Ok(json!(list(c)?)));
    }
    if ch == "literature.papers.pin" {
        reject_unknown(m, &["projectId", "paperId", "pinned"], ch)?;
        let paper = required_id(m, "paperId")?;
        let pinned = arg(m, "pinned")?.as_bool().ok_or_else(|| invalid("expected a boolean", "pinned"))?;
        return l.write(p, |c| {
            linked(c, p, &paper)?;
            let key = format!("literature.pin.{paper}");
            if pinned {
                c.execute(
                    "INSERT OR IGNORE INTO project_settings(key,value,updated_at) VALUES(?,'true',?)",
                    params![key, now_iso()],
                ).map_err(db)?;
            } else {
                c.execute("DELETE FROM project_settings WHERE key=?", [key]).map_err(db)?;
            }
            Ok(json!({"pinned":pinned}))
        });
    }
    if ch == "literature.papers.link" || ch == "literature.papers.unlink" {
        reject_unknown(m, &["projectId", "paperId"], ch)?;
        let paper = &required_id(m, "paperId")?;
        if ch == "literature.papers.link" {
            l.link(p, paper, &[], actor)?;
            return l.get_paper(p, paper);
        }
        l.require_paper(paper)?;
        return l.write(p,|c|{
            let notes=rows(c,"SELECT id FROM notes WHERE kind='paper_note' AND paper_id=? AND deleted_at IS NULL",[paper],|r|r.get::<_,String>(0))?;
            let removed=c.execute("DELETE FROM project_papers WHERE project_id=? AND paper_id=?",params![p,paper]).map_err(db)?;
            c.execute("DELETE FROM project_settings WHERE key=?", [format!("literature.pin.{paper}")]).map_err(db)?;
            Ok(json!({"unlinked":removed>0,"detachedNoteIds":notes}))
        });
    }
    l.write(p,|c|{
        let id=match ch{
            "literature.folders.create"=>{
                reject_unknown(m,&["projectId","parentId","name"],ch)?;
                ensure(c,optional_string(m,"parentId")?.as_deref(),&required_string(m,"name")?,false)?
            }
            "literature.folders.update"=>{
                reject_unknown(m,&["projectId","id","parentId","name"],ch)?;
                let id=required_id(m,"id")?;
                let (old,parent)=require(c,&id)?;
                let parent=if m.contains_key("parentId"){optional_string(m,"parentId")?}else{parent};
                if let Some(parent)=&parent{
                    if c.query_row(&format!("{TREE} SELECT 1 FROM subtree WHERE id=?"),params![id,parent],|_|Ok(())).optional().map_err(db)?.is_some(){return Err(invalid("不能移到自身或下级目录","parentId"))}
                }
                let n=optional_string(m,"name")?.unwrap_or(old);
                let n=name(&n)?;
                if sibling(c,parent.as_deref(),n)?.is_some_and(|other|other!=id){return Err(conflict("同名文件夹已存在"))}
                c.execute("UPDATE paper_folders SET parent_id=?,name=?,name_key=? WHERE id=?",params![parent,n,n.to_lowercase(),id]).map_err(db)?;
                id
            }
            "literature.folders.delete"=>{
                let id=required_id(m,"id")?;
                if actor=="mcp"{
                    reject_unknown(m,&["projectId","id","expectedHash"],ch)?;
                    if deletion_impact(c,p,&id)?["hash"]!=required_string(m,"expectedHash")?{
                        return Err(AppError::new(ErrorCode::ConfirmationScopeMismatch,"文献文件夹内容已变化，请重新确认"))
                    }
                }else{
                    reject_unknown(m,&["projectId","id"],ch)?;
                    require(c,&id)?;
                }
                c.execute("DELETE FROM paper_folders WHERE id=?",[id]).map_err(db)?;
                return Ok(json!({"deleted":true}))
            }
            "literature.folders.file"=>{
                reject_unknown(m,&["projectId","paperIds","folderId","action"],ch)?;
                let id=required_id(m,"folderId")?;
                require(c,&id)?;
                let action=required_string(m,"action")?;
                let papers=ids(m,"paperIds")?;
                if papers.is_empty()||!matches!(action.as_str(),"add"|"move"|"remove"){return Err(bad("请选择文献和操作"))}
                for paper in &papers{
                    linked(c,p,paper)?;
                    let group="(paper_id=? OR paper_id IN (SELECT paper_id FROM paper_versions WHERE primary_id=?))";
                    if action=="remove"{
                        c.execute(&format!("{TREE} DELETE FROM paper_folder_items WHERE folder_id IN (SELECT id FROM subtree) AND {group}"),params![id,paper,paper]).map_err(db)?;
                    }else{
                        if action=="move"{c.execute(&format!("DELETE FROM paper_folder_items WHERE {group}"),params![paper,paper]).map_err(db)?;}
                        c.execute("INSERT INTO paper_folder_items(folder_id,project_id,paper_id) VALUES(?,?,?) ON CONFLICT DO NOTHING",params![id,p,paper]).map_err(db)?;
                    }
                }
                return Ok(json!({"count":papers.len()}))
            }
            _=>return Err(bad("未注册的文件夹操作"))
        };
        list(c)?.into_iter().find(|v|v["id"]==id).ok_or_else(||absent("文献文件夹不存在"))
    })
}
