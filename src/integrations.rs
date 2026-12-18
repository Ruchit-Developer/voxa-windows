// Explicit CLI modes. Never open a listener or expose history at GUI startup.
use super::{bundled_tagger, engine, import, meeting, tagger};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    ffi::CString,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};
const MAX: u64 = 1024 * 1024;
const HELP:&str="Voxa local tools
  voxa cleanup 'text'
  voxa summarize 'transcript'
  voxa transcribe FILE [parakeet|base|small] [auto|en|es|…]
  voxa meeting FILE [parakeet|base|small] [auto|en|es|…]
  voxa serve [--audio-dir DIRECTORY]
  voxa mcp [--audio-dir DIRECTORY]
Use - to read text from stdin. API and MCP only accept audio inside an explicitly shared directory.";
struct Tools {
    root: Option<PathBuf>,
    cleanup: Option<tagger::Tagger>,
    speech: Option<(usize, transcribe_cpp::Session)>,
}
impl Tools {
    fn new(root: Option<PathBuf>) -> Self {
        Self {
            root,
            cleanup: None,
            speech: None,
        }
    }
    fn call(&mut self, name: &str, args: &Value) -> Result<Value> {
        let field = |k: &str| {
            args[k]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("Missing input")
        };
        if name == "summarize" {
            return Ok(json!({"summary":meeting::summarize(field("text")?)}));
        }
        let opts = tagger::Options {
            spoken: true,
            ..Default::default()
        };
        if name == "cleanup" {
            let text = field("text")?;
            if self.cleanup.is_none() {
                self.cleanup = Some(bundled_tagger()?)
            }
            let (text, ok) = tagger::process(self.cleanup.as_ref(), text, &opts);
            return Ok(json!({"text":text,"model_used":ok}));
        }
        ensure!(
            matches!(name, "transcribe" | "meeting"),
            "Unknown operation"
        );
        let root = self
            .root
            .as_ref()
            .context("Audio access disabled. Supply --audio-dir.")?;
        let speakers = match args.get("speakers") {
            None => true,
            Some(_) if name != "meeting" => bail!("speakers is only supported for meeting"),
            Some(value) => value.as_bool().context("speakers must be a boolean")?,
        };
        let index = match args.get("model") {
            None => 0,
            Some(value) => match value.as_str().context("model must be a string")? {
                "parakeet" => 0,
                "base" => 1,
                "small" => 2,
                _ => bail!("Unknown speech model"),
            },
        };
        let lang = match args.get("language") {
            None => "",
            Some(value) if value == "auto" => "",
            Some(value) => {
                let code = value.as_str().context("language must be a string")?;
                ensure!(
                    code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase()),
                    "Use auto or a two-letter language code"
                );
                code
            }
        };
        ensure!(
            index != 0 || lang.is_empty() || lang == "en",
            "Use base or small for multilingual audio"
        );
        let path = resolve(root, field("file")?)?;
        let path = CString::new(path.to_str().context("Expected UTF-8 path")?)?;
        if name == "transcribe" && self.cleanup.is_none() {
            self.cleanup = Some(bundled_tagger()?);
        }
        if self.speech.as_ref().map(|s| s.0) != Some(index) {
            self.speech = None;
            self.speech = Some((
                index,
                transcribe_cpp::Model::load(engine::available(index)?)?.session()?,
            ));
        }
        let session = &mut self.speech.as_mut().unwrap().1;
        if name == "meeting" {
            let diarizer = if speakers {
                Some(engine::speakers(false)?)
            } else {
                None
            };
            return Ok(serde_json::to_value(meeting::run(
                meeting::Input::File(path),
                session,
                index,
                lang,
                diarizer,
                |_| {},
                || false,
            )?)?);
        }
        let report = import::run(&path, session, index, lang, self.cleanup.as_ref(), &opts)?;
        Ok(
            json!({"text":report.cleaned,"raw":report.raw,"language":report.language,"seconds":report.seconds}),
        )
    }
}
fn resolve(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root
        .join(name)
        .canonicalize()
        .context("Audio file unavailable")?;
    ensure!(
        path.starts_with(root) && path.is_file(),
        "Audio file outside shared folder"
    );
    ensure!(
        matches!(
            path.extension()
                .and_then(|x| x.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            "wav" | "aiff" | "aif" | "mp3" | "m4a" | "flac" | "caf" | "aac"
        ),
        "Expected an audio file"
    );
    Ok(path)
}
fn descriptions(audio: bool) -> Vec<Value> {
    let mut tools = Vec::new();
    for (name, desc) in [
        ("cleanup", "Clean English dictation locally"),
        ("summarize", "Extract highlights, decisions and follow-ups"),
        ("transcribe", "Transcribe a shared audio file"),
        (
            "meeting",
            "Transcribe a shared meeting with numbered speakers and summary",
        ),
    ] {
        let file = matches!(name, "meeting" | "transcribe");
        if file && !audio {
            continue;
        }
        let mut props = if file {
            json!({"file":{"type":"string","description":"Path relative to the shared audio directory"},"model":{"type":"string","enum":["parakeet","base","small"]},"language":{"type":"string"}})
        } else {
            json!({"text":{"type":"string"}})
        };
        if name == "meeting" {
            props["speakers"] = json!({"type":"boolean"});
        }
        tools.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":props,"required":[if file{"file"}else{"text"}]}}));
    }
    tools
}
fn rpc(tools: &mut Tools, request: Value) -> Option<Value> {
    let id = &request["id"];
    let error = |code: i32, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
    if request["jsonrpc"] != "2.0" || !request["method"].is_string() {
        return Some(error(-32600, "Invalid request"));
    }
    request.get("id")?;
    let params = &request["params"];
    let result = match request["method"].as_str()? {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| {
                    matches!(
                        *v,
                        "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
                    )
                })
                .unwrap_or("2025-06-18");
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"voxa","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":descriptions(tools.root.is_some())}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(-32602, "Missing tool name"));
            };
            let (failed, text) = match tools.call(name, &params["arguments"]) {
                Ok(v) => (false, v.to_string()),
                Err(e) => (true, e.to_string()),
            };
            json!({"isError":failed,"content":[{"type":"text","text":text}]})
        }
        _ => return Some(error(-32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
fn mcp(mut tools: Tools) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    loop {
        let mut line = Vec::new();
        if input.by_ref().take(MAX + 1).read_until(b'\n', &mut line)? == 0 {
            break;
        }
        ensure!(line.len() as u64 <= MAX, "Request too large");
        let reply = match serde_json::from_slice(&line) {
            Ok(v) => rpc(&mut tools, v),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(value) = reply {
            writeln!(out, "{value}")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn http(stream: &mut UnixStream, tools: &mut Tools) -> Result<Value> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut input = BufReader::new(stream);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        ensure!(
            head.len() < 8192 && input.by_ref().take(8192).read_until(b'\n', &mut head)? > 0,
            "Invalid headers"
        );
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    ensure!(req.parse(&head)?.is_complete(), "Incomplete request");
    if req.method == Some("GET") && req.path == Some("/v1/health") {
        return Ok(json!({"ready":true,"audio":tools.root.is_some()}));
    }
    ensure!(req.method == Some("POST"), "Use POST");
    let name = req
        .path
        .and_then(|s| s.strip_prefix("/v1/"))
        .context("Invalid endpoint")?;
    let mut len = None;
    for h in req.headers.iter() {
        ensure!(
            !h.name.eq_ignore_ascii_case("Transfer-Encoding"),
            "Use Content-Length"
        );
        if h.name.eq_ignore_ascii_case("Content-Length") {
            ensure!(len.is_none(), "Ambiguous length");
            len = Some(std::str::from_utf8(h.value)?.parse::<usize>()?);
        }
    }
    let length = len.context("Content-Length required")?;
    ensure!(length <= MAX as usize, "Request too large");
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    tools.call(name, &serde_json::from_slice(&bytes)?)
}
fn serve(mut tools: Tools) -> Result<()> {
    let dir = PathBuf::from(std::env::var_os("HOME").context("Missing HOME")?).join(".voxa");
    if !dir.exists() {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&dir)?
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "Use a private ~/.voxa directory (0700)"
    );
    let socket = dir.join("api.sock");
    if let Ok(existing) = socket.symlink_metadata() {
        use std::os::unix::fs::FileTypeExt;
        ensure!(
            existing.file_type().is_socket()
                && UnixStream::connect(&socket)
                    .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused),
            "Socket path already in use"
        );
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    eprintln!("Voxa listening on {}", socket.display());
    for conn in listener.incoming() {
        let mut stream = conn?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let (status, body) = match http(&mut stream, &mut tools) {
            Ok(v) => ("200 OK", v.to_string()),
            Err(e) => (
                "400 Bad Request",
                json!({"error":e.to_string()}).to_string(),
            ),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    Ok(())
}
pub fn launch() -> Result<bool> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(false);
    };
    match command {
        "--help" | "-h" | "help" => println!("{HELP}"),
        "mcp" | "serve" => {
            let root = match &args[1..] {
                [] => None,
                [flag, path] if flag == "--audio-dir" => {
                    let root = fs::canonicalize(path)?;
                    ensure!(root.is_dir(), "Expected a directory");
                    Some(root)
                }
                _ => bail!("{HELP}"),
            };
            if command == "serve" {
                serve(Tools::new(root))?
            } else {
                mcp(Tools::new(root))?
            }
        }
        "cleanup" | "summarize" | "transcribe" | "meeting" => {
            let arg = args.get(1).context(HELP)?;
            let (root, params) = if matches!(command, "meeting" | "transcribe") {
                ensure!(args.len() <= 4, "{HELP}");
                let path = fs::canonicalize(arg)?;
                let mut params = json!({"file":path});
                for (key, value) in ["model", "language"].into_iter().zip(&args[2..]) {
                    params[key] = json!(value);
                }
                (path.parent().map(Path::to_owned), params)
            } else {
                let mut text = args[1..].join(" ");
                if arg == "-" {
                    ensure!(args.len() == 2, "Use - alone to read standard input");
                    text.clear();
                    io::stdin().take(MAX + 1).read_to_string(&mut text)?;
                }
                ensure!(text.len() <= MAX as usize, "Input too large");
                (None, json!({"text":text}))
            };
            println!("{}", Tools::new(root).call(command, &params)?);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[test]
fn invalid_audio_options_fail_before_loading_models() {
    let mut tools = Tools::new(Some(PathBuf::from(".")));
    for (name, args, key) in [
        ("meeting", json!({"speakers":"false"}), "speakers"),
        ("meeting", json!({"model":null}), "model"),
        ("transcribe", json!({"language":42}), "language"),
        ("transcribe", json!({"speakers":false}), "speakers"),
    ] {
        let error = tools.call(name, &args).unwrap_err();
        assert!(error.to_string().contains(key), "{error}");
        assert!(tools.speech.is_none() && tools.cleanup.is_none());
    }
}

#[test]
fn restricted_mcp() {
    let mut tools = Tools::new(None);
    let reply = rpc(
        &mut tools,
        json!({"id":1,"jsonrpc":"2.0","method":"tools/list"}),
    )
    .unwrap();
    assert_eq!(reply["result"]["tools"].as_array().unwrap().len(), 2);
    assert!(tools.call("meeting", &json!({"file":"x.wav"})).is_err());
    assert!(
        rpc(
            &mut tools,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .is_none()
    );
}
