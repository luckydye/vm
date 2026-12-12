//! Package caches every VM uses, listed in `~/.vm/caches` as `MANAGER URL`
//! lines. The guest agent serves each on its loopback and points the package
//! manager there; the host relays its connections to the URL, so a cache on
//! the host, or one only the host reaches, serves every VM.

use crate::{instance, protocol::Cache};
use std::fs;

pub fn configured() -> Result<Vec<Cache>, String> {
    let path = instance::home().join("caches");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (manager, url) = line
                .split_once(char::is_whitespace)
                .ok_or_else(|| format!("invalid line {line:?} in {}; expected MANAGER URL", path.display()))?;
            let cache = Cache {
                manager: manager.to_owned(),
                url: url.trim().to_owned(),
            };
            address(&cache.url).map_err(|error| format!("{error} in {}", path.display()))?;
            Ok(cache)
        })
        .collect()
}

/// The `HOST:PORT` of an `http://HOST:PORT/PATH` URL. The relay passes bytes
/// through, so the guest speaks to the cache itself and https could not verify.
pub fn address(url: &str) -> Result<&str, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("cache URL {url:?} does not start with http://"))?;
    let address = rest.split('/').next().unwrap();
    if !address.contains(':') {
        return Err(format!("cache URL {url:?} names no port"));
    }
    Ok(address)
}
