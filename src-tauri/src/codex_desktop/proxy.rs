use serde::{Deserialize, Serialize};
use url::Url;

#[cfg(windows)]
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum ProxyValue {
    Address(String),
    Credentials {
        address: String,
        dpapi: Option<String>,
    },
}

/// Provider metadata can be copied, backed up or synced. Only the launcher decrypts it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "ProxyValue")]
pub struct CardProxy(ProxyValue);

fn parse_address(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "Codex 桌面代理地址格式无效。")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Codex 桌面代理须为 HTTP 或 HTTPS 代理地址。".into());
    }
    Ok(url)
}

impl CardProxy {
    fn from_url(url: Url) -> Result<Self, String> {
        let address = url.origin().ascii_serialization();
        if url.username().is_empty() && url.password().is_none() {
            return Ok(Self(ProxyValue::Address(address)));
        }
        #[cfg(windows)]
        {
            let encrypted = super::windows::protect(url.as_str().as_bytes(), true)
                .map_err(|_| "Windows 无法加密卡片代理凭据。")?;
            Ok(Self(ProxyValue::Credentials {
                address,
                dpapi: Some(URL_SAFE_NO_PAD.encode(encrypted)),
            }))
        }
        #[cfg(not(windows))]
        Err("请在 Windows 上设置或迁移带认证的 Codex 桌面代理。".into())
    }
}

impl TryFrom<ProxyValue> for CardProxy {
    type Error = String;

    fn try_from(input: ProxyValue) -> Result<Self, Self::Error> {
        match input {
            ProxyValue::Address(raw) => Self::from_url(parse_address(&raw)?),
            ProxyValue::Credentials { address, dpapi } => {
                // A damaged legacy address has no displayable endpoint after redaction.
                if address.is_empty() && dpapi.is_none() {
                    return Ok(Self(ProxyValue::Credentials { address, dpapi }));
                }
                let address = parse_address(&address)?.origin().ascii_serialization();
                Ok(Self(ProxyValue::Credentials { address, dpapi }))
            }
        }
    }
}

pub(crate) fn protect_legacy_addresses(
    conn: &rusqlite::Connection,
) -> Result<(), crate::error::AppError> {
    // A live database may hold the only copy. Migrate only recoverable credentials.
    #[cfg(windows)]
    return rewrite_legacy_addresses(conn, |raw| {
        parse_address(raw).ok().map(CardProxy::from_url).transpose()
    });
    #[cfg(not(windows))]
    {
        let _ = conn;
        Ok(())
    }
}

/// Unmigrated credentials stay in the original. Restores and SQL exports publish
/// a copy that requires re-entry instead of silently using an anonymous proxy.
pub(crate) fn redact_legacy_addresses_in_copy(
    conn: &rusqlite::Connection,
) -> Result<(), crate::error::AppError> {
    rewrite_legacy_addresses(conn, |raw| {
        Ok(Some(CardProxy(ProxyValue::Credentials {
            address: parse_address(raw)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default(),
            dpapi: None,
        })))
    })
}

fn rewrite_legacy_addresses(
    conn: &rusqlite::Connection,
    replacement: impl Fn(&str) -> Result<Option<CardProxy>, String>,
) -> Result<(), crate::error::AppError> {
    use crate::error::AppError;
    let mut select = conn.prepare(
        "SELECT id, json_extract(meta, '$.codexDesktopProxyUrl') FROM providers
         WHERE app_type = 'codex' AND CASE WHEN json_valid(meta) THEN
             json_type(meta, '$.codexDesktopProxyUrl') = 'text'
             AND instr(json_extract(meta, '$.codexDesktopProxyUrl'), '@') > 0 END",
    )?;
    let rows = select
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, raw) in rows {
        let Some(proxy) = replacement(&raw).map_err(AppError::Config)? else {
            continue;
        };
        let protected =
            serde_json::to_string(&proxy).map_err(|source| AppError::JsonSerialize { source })?;
        conn.execute(
            "UPDATE providers SET meta = json_set(meta, '$.codexDesktopProxyUrl', json(?1))
             WHERE app_type = 'codex' AND id = ?2",
            rusqlite::params![protected, id],
        )?;
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn select(card: Option<&CardProxy>, global: Option<&str>) -> Result<Url, String> {
    match card.map(|proxy| &proxy.0) {
        None => parse_address(
            global
                .filter(|s| !s.trim().is_empty())
                .ok_or("请在此供应商或网络设置中填写 HTTP(S) 代理。")?,
        ),
        Some(ProxyValue::Address(address)) => parse_address(address),
        Some(ProxyValue::Credentials { address, dpapi }) => {
            let unavailable = "此设备无法读取卡片代理凭据，请重新填写带认证的代理地址。";
            #[cfg(windows)]
            {
                let bytes = URL_SAFE_NO_PAD
                    .decode(dpapi.as_deref().ok_or(unavailable)?)
                    .map_err(|_| unavailable)?;
                let decrypted = super::windows::protect(&bytes, false).map_err(|_| unavailable)?;
                let url = parse_address(std::str::from_utf8(&decrypted).map_err(|_| unavailable)?)?;
                if url.origin().ascii_serialization() != *address {
                    return Err(unavailable.into());
                }
                Ok(url)
            }
            #[cfg(not(windows))]
            {
                let _ = (address, dpapi);
                Err(unavailable.into())
            }
        }
    }
}
