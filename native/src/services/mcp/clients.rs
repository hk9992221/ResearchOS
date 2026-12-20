use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use subtle::ConstantTimeEq;

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| internal("Random generator unavailable"))?;
    Ok(bytes)
}
fn derive(token: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let p = scrypt::Params::new(14, 8, 1, 32).map_err(internal)?;
    let mut key = [0u8; 32];
    scrypt::scrypt(token.as_bytes(), salt, &p, &mut key).map_err(internal)?;
    Ok(key)
}
fn hash(token: &str) -> Result<String> {
    let salt = random::<16>()?;
    Ok([
        "scrypt",
        "1",
        &B64.encode(salt),
        &B64.encode(derive(token, &salt)?),
    ]
    .join("$"))
}
fn verify(token: &str, stored: &str) -> bool {
    let Some((s, h)) = stored
        .strip_prefix("scrypt$1$")
        .and_then(|text| text.split_once('$'))
    else {
        return false;
    };
    let (Ok(salt), Ok(key)) = (B64.decode(s), B64.decode(h)) else {
        return false;
    };
    salt.len() == 16
        && key.len() == 32
        && derive(token, &salt).is_ok_and(|v| bool::from(v.ct_eq(&key)))
}
fn row(r: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"transport":r.get::<_,String>(2)?,"createdAt":r.get::<_,String>(3)?,"lastSeenAt":r.get::<_,Option<String>>(4)?,"enabled":r.get::<_,bool>(5)?}),
    )
}
const SELECT: &str = "SELECT id,name,transport,created_at,last_seen_at,enabled FROM mcp_client";
impl Host {
    pub(super) fn clients(&self, g: &WorkspaceId, cmd: &str, a: &Value) -> Result {
        let db = self.db(g)?;
        let enabled = a
            .get("enabled")
            .map(|v| v.as_bool().ok_or_else(|| invalid("Invalid enabled flag")))
            .transpose()?;
        let name = if a.get("name").is_some() || cmd == "mcp.clients.create" {
            let text = required(a, "name")?;
            if text.chars().count() > 100 {
                return Err(invalid("Client name too long"));
            }
            Some(text)
        } else {
            None
        };
        let one = |key: &str| {
            with(&db, |c| {
                c.query_row(&format!("{SELECT} WHERE id=?1"), [key], row)
            })
        };
        let result = match cmd {
            "mcp.clients.list" => {
                return Ok(json!(rows(
                    &db,
                    &format!("{SELECT} ORDER BY created_at DESC,id DESC"),
                    [],
                    row
                )?))
            }
            "mcp.clients.create" => {
                let token = B64.encode(random::<32>()?);
                let digest = hash(&token)?;
                let key = id();
                with(&db, |c| {
                    c.execute("INSERT INTO mcp_client(id,name,transport,created_at,enabled,token_hash) VALUES(?1,?2,'http',?3,?4,?5)",params![key,name,now_timestamp(),enabled.unwrap_or(true),digest])
                })?;
                json!({"client":one(&key)?,"token":token})
            }
            "mcp.clients.update" => {
                let key = required(a, "clientId")?;
                with(&db, |c| {
                    c.execute("UPDATE mcp_client SET name=coalesce(?1,name),enabled=coalesce(?2,enabled) WHERE id=?3",params![name,enabled,key])
                })?;
                one(key)?
            }
            "mcp.clients.delete" => {
                let key = required(a, "clientId")?;
                if with(&db, |c| {
                    c.execute("DELETE FROM mcp_client WHERE id=?1", [key])
                })? == 0
                {
                    return Err(missing("MCP client not found"));
                }
                json!({"deleted":true})
            }
            _ => return Err(invalid("Unknown client command")),
        };
        event(
            self.events.as_ref(),
            "mcp.status.changed",
            json!({"status":self.status()?}),
        );
        Ok(result)
    }
    pub(super) fn authenticate(&self, g: &WorkspaceId, token: &str) -> Result<String> {
        let denied = || AppError::new(ErrorCode::Forbidden, "Invalid MCP client");
        if token.is_empty() || token.len() > 512 {
            return Err(denied());
        }
        let _guard = lock(&self.auth);
        let db = self.db(g)?;
        let pairs = with(&db, |c| {
            let mut stmt = c.prepare(
                "SELECT id,token_hash FROM mcp_client WHERE enabled=1 AND transport='http'",
            )?;
            let it =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            it.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let legacy = crate::storage::sha256::hex_digest(token.as_bytes());
        for (key, old) in pairs {
            let upgrade = bool::from(old.as_bytes().ct_eq(legacy.as_bytes()));
            if !upgrade && !verify(token, &old) {
                continue;
            }
            let next = if upgrade { hash(token)? } else { old.clone() };
            let n = with(&db, |c| {
                c.execute("UPDATE mcp_client SET token_hash=?1,last_seen_at=?2 WHERE id=?3 AND enabled=1 AND token_hash=?4",params![next,now_timestamp(),key,old])
            })?;
            if n == 1 {
                return Ok(key);
            }
        }
        Err(denied())
    }
}
