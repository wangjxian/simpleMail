use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    os::unix::{fs::OpenOptionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

const REQUEST_MAX: u64 = 1024 * 1024;
const RESPONSE_MAX: u64 = 40 * 1024 * 1024;
const HELP: &str = "simplemail COMMAND [--account ID] [--json]
All commands except accounts require --account ID. Output is always JSON.
  accounts | folders | outbox
  list [--folder ID] [--unread] [--limit 1..100] [--cursor CURSOR]
  search QUERY [--remote | --unread --cursor CURSOR] [--limit 1..100]
  read ID | thread ID
  attachment MESSAGE_ID --attachment ID --output NEW_FILE
  draft create --to EMAIL [--to EMAIL ...] --subject TEXT BODY
  draft list | draft get ID | draft send ID (opens App for review)
  reply ID BODY (creates a draft)
  mark-read ID | mark-unread ID | star ID | unstar ID | archive ID | trash ID
  move ID --folder ID
BODY = --body TEXT or --body-file PATH (use - for stdin)";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn positive(s: &str) -> Result<i64> {
    Ok(s.parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or("expected a positive integer")?)
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<(Value, Option<PathBuf>)> {
    let mut command = args.next().ok_or("missing command")?;
    if command == "draft" {
        command = format!("draft-{}", args.next().ok_or("missing draft subcommand")?);
    }
    let (positional, options): (_, &[&str]) = match command.as_str() {
        "accounts" | "folders" | "outbox" | "draft-list" => (None, &[]),
        "list" => (None, &["folder", "unread", "limit", "cursor"]),
        "search" => (Some("query"), &["remote", "unread", "limit", "cursor"]),
        "draft-create" => (None, &["to", "subject", "body", "body-file"]),
        "reply" => (Some("id"), &["body", "body-file"]),
        "move" => (Some("id"), &["folder"]),
        "attachment" => (Some("id"), &["attachment", "output"]),
        "read" | "thread" | "draft-get" | "draft-send" | "mark-read" | "mark-unread" | "star"
        | "unstar" | "archive" | "trash" => (Some("id"), &[]),
        _ => return Err("unknown command, use --help".into()),
    };
    let mut req = json!({"command": command});
    if let Some(key) = positional {
        let s = args
            .next()
            .filter(|s| !s.trim().is_empty() && !s.starts_with("--"))
            .ok_or("missing ID or query")?;
        req[key] = if key == "id" {
            json!(positive(&s)?)
        } else {
            json!(s)
        };
    }
    let mut output = None;
    while let Some(arg) = args.next() {
        if arg == "--json" {
            continue;
        }
        let key = arg.strip_prefix("--").ok_or("expected --option")?;
        if !(options.contains(&key) || key == "account" && command != "accounts") {
            return Err(format!("unsupported option {arg}").into());
        }
        let field = if key == "body-file" { "body" } else { key };
        if (field != "to" && req.get(field).is_some()) || (field == "output" && output.is_some()) {
            return Err(format!("duplicate option {arg}").into());
        }
        if matches!(key, "remote" | "unread") {
            req[key] = json!(true);
            continue;
        }
        let value = args
            .next()
            .filter(|s| !s.trim().is_empty() && !s.starts_with("--"))
            .ok_or_else(|| format!("missing value for {arg}"))?;
        req[field] = match key {
            "folder" | "attachment" => json!(positive(&value)?),
            "limit" => {
                let n = positive(&value)?;
                if n > 100 {
                    return Err("limit must be 1..100".into());
                }
                json!(n)
            }
            "output" => {
                output = Some(PathBuf::from(value));
                continue;
            }
            "to" => {
                if req["to"].is_null() {
                    req["to"] = json!([]);
                }
                req["to"].as_array_mut().unwrap().push(json!(value));
                continue;
            }
            "body-file" => {
                let input: Box<dyn Read> = if value == "-" {
                    Box::new(io::stdin())
                } else {
                    Box::new(File::open(value)?)
                };
                let mut s = String::new();
                input.take(REQUEST_MAX + 1).read_to_string(&mut s)?;
                if s.trim().is_empty() {
                    return Err("empty body".into());
                }
                json!(s)
            }
            _ => json!(value),
        };
    }
    if command != "accounts" && req["account"].is_null() {
        return Err("missing --account".into());
    }
    if req["remote"] == true && (!req["cursor"].is_null() || req["unread"] == true) {
        return Err("--remote cannot use --unread or --cursor".into());
    }
    match command.as_str() {
        "move" if req["folder"].is_null() => return Err("missing --folder".into()),
        "attachment" if req["attachment"].is_null() || output.is_none() => {
            return Err("expected --attachment and --output".into());
        }
        "draft-create" if req["to"].is_null() || req["subject"].is_null() => {
            return Err("expected --to and --subject".into());
        }
        "draft-create" | "reply" if req["body"].is_null() => {
            return Err("expected --body or --body-file".into());
        }
        _ => {}
    }
    Ok((req, output))
}

#[cfg(target_os = "macos")]
fn check_peer(stream: &UnixStream) -> Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
        fn geteuid() -> u32;
    }
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the descriptor and both output pointers remain valid throughout this call.
    if unsafe { getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) != 0 || uid != geteuid() } {
        return Err("unexpected SimpleMail socket owner".into());
    }
    Ok(())
}

fn exchange(mut stream: UnixStream, req: &Value) -> Result<Value> {
    #[cfg(target_os = "macos")]
    check_peer(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut bytes = serde_json::to_vec(req)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > REQUEST_MAX {
        return Err("request exceeds 1 MiB".into());
    }
    stream.write_all(&bytes)?;
    let mut reply = Vec::new();
    stream.take(RESPONSE_MAX + 1).read_to_end(&mut reply)?;
    if reply.len() as u64 > RESPONSE_MAX {
        return Err("response exceeds 40 MiB".into());
    }
    let value: Value = serde_json::from_slice(&reply)?;
    if !value.is_object() {
        return Err("invalid response".into());
    }
    if let Some(error) = value.get("error") {
        return Err(error.as_str().unwrap_or("App error").into());
    }
    Ok(value)
}

#[cfg(target_os = "macos")]
fn quarantine(file: &File) -> io::Result<()> {
    use std::{os::fd::AsRawFd, time::SystemTime};
    unsafe extern "C" {
        fn fsetxattr(
            fd: i32,
            name: *const i8,
            data: *const u8,
            size: usize,
            position: u32,
            options: i32,
        ) -> i32;
    }
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let attr = format!("0081;{:x};SimpleMail;", now.as_secs());
    // SAFETY: tag the opened descriptor before writing any attachment bytes.
    if unsafe {
        fsetxattr(
            file.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            attr.as_ptr(),
            attr.len(),
            0,
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn save_attachment(path: &Path, reply: &Value) -> Result<Value> {
    let bytes = STANDARD.decode(reply["data"].as_str().ok_or("missing attachment data")?)?;
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    #[cfg(target_os = "macos")]
    quarantine(&file)?;
    file.write_all(&bytes)?;
    Ok(json!({"path":path, "bytes":bytes.len()}))
}

fn run() -> Result<Value> {
    let mut args = env::args().skip(1).peekable();
    if matches!(
        args.peek().map(String::as_str),
        None | Some("-h" | "--help")
    ) {
        return Ok(json!({"help":HELP}));
    }
    let (req, output) = parse(args)?;
    let path = PathBuf::from(env::var_os("HOME").ok_or("missing HOME")?)
        .join("Library/Containers/dev.wangjx.SimpleMail/Data/agent.sock");
    let stream = UnixStream::connect(path)
        .map_err(|e| format!("Open SimpleMail and enable Agent access ({e})"))?;
    let reply = exchange(stream, &req)?;
    match output {
        Some(path) => save_attachment(&path, &reply),
        None => Ok(reply),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}", json!({"error":e.to_string()}));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    fn request(args: &str) -> Result<Value> {
        Ok(parse(args.split_whitespace().map(str::to_owned))?.0)
    }

    #[test]
    fn scoped_commands() {
        assert_eq!(
            request("draft create --account a --to b --to c --subject hello --body world").unwrap(),
            json!({"command":"draft-create","account":"a","to":["b","c"],"subject":"hello","body":"world"})
        );
        for bad in [
            "read 1",
            "trash 0 --account a",
            "move 4 --account a",
            "draft send 4 --account a --force",
            "search q --account a --remote --unread",
            "list --account a --limit 101",
        ] {
            assert!(request(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ipc_roundtrip() {
        for (reply, ok) in [
            (r#"{"items":[]}"#, true),
            (r#"{"error":"disabled"}"#, false),
            ("oops", false),
        ] {
            let (client, mut server) = UnixStream::pair().unwrap();
            let worker = std::thread::spawn(move || {
                let mut line = String::new();
                BufReader::new(&server).read_line(&mut line).unwrap();
                assert_eq!(line, "{\"command\":\"accounts\"}\n");
                server.write_all(reply.as_bytes()).unwrap();
            });
            assert_eq!(exchange(client, &request("accounts").unwrap()).is_ok(), ok);
            worker.join().unwrap();
        }
    }

    #[test]
    fn attachment_does_not_replace_files() {
        let path = env::temp_dir().join(format!("simplemail-cli-test-{}", std::process::id()));
        save_attachment(&path, &json!({"data":"YWJj"})).unwrap();
        assert!(save_attachment(&path, &json!({"data":"ZA=="})).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(&path)
                .output()
                .unwrap()
                .status
                .success()
        );
        std::fs::remove_file(path).unwrap();
    }
}
