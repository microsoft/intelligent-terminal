use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::opencode_plugins_dir;

const MAX_CONFIG: u64 = 1024 * 1024;
const CONFIGS: [&str; 2] = ["opencode.json", "opencode.jsonc"];

pub(super) fn strip_jsonc(text: &str) -> Result<Vec<u8>, ()> {
    let bytes = text.as_bytes();
    let mut json = bytes.to_vec();
    let mut start = 0;
    let mut comma = None;
    while start < bytes.len() {
        let mut end = start + 1;
        match bytes[start] {
            b' ' | b'\r' | b'\n' | b'\t' => {}
            b'/' if bytes.get(end) == Some(&b'/') => {
                while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
                    end += 1;
                }
                json[start..end].fill(b' ');
            }
            b'/' if bytes.get(end) == Some(&b'*') => {
                let close = bytes[end + 1..]
                    .windows(2)
                    .position(|pair| pair == b"*/")
                    .ok_or(())?;
                end += close + 3;
                json[start..end].fill(b' ');
            }
            b'"' => {
                comma = None;
                loop {
                    match *bytes.get(end).ok_or(())? {
                        b'\\' => end += 2,
                        b'"' => {
                            end += 1;
                            break;
                        }
                        _ => end += 1,
                    }
                }
            }
            b',' => comma = Some(start),
            b']' | b'}' => {
                if let Some(index) = comma.take() {
                    json[index] = b' ';
                }
            }
            _ => comma = None,
        }
        start = end;
    }
    Ok(json)
}

pub(super) fn protects_text(text: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Config {
        #[serde(default)]
        plugins: Vec<Value>,
    }

    strip_jsonc(text.trim_start_matches('\u{feff}'))
        .and_then(|json| serde_json::from_slice::<Config>(&json).map_err(|_| ()))
        .map_or(true, |config| {
            config
                .plugins
                .iter()
                .any(|entry| matches!(entry.as_str(), Some("-wt-agent-hooks" | "-*")))
        })
}

fn protects_file(path: &Path) -> bool {
    use std::io::Read;

    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_CONFIG => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        _ => return true,
    }
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_CONFIG + 1).read_to_string(&mut text))
        .map_or(true, |len| len as u64 > MAX_CONFIG || protects_text(&text))
}

pub(super) fn protects(home: &Path) -> bool {
    let paths = opencode_plugins_dir(home);
    let Some(root) = paths.parent() else {
        return true;
    };
    let default = home.join(".config").join("opencode");
    let configured = std::env::var_os("OPENCODE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let protected = [Some(root), Some(default.as_path()), configured.as_deref()]
        .into_iter()
        .flatten()
        .any(|root| CONFIGS.iter().any(|name| protects_file(&root.join(name))));
    protected
}
