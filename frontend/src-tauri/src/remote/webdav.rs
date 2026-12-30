//! WebDAV (RFC 4918): Nextcloud, ownCloud, Apache, IIS, NAS boxes.

use super::{clean_path, decode, encode, http, http_date, not_root, parent, tls, xml, Abilities, Entry, RemoteError, RemoteStore, Result, Sink};
use reqwest::{Method, Response};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::time::Duration;

pub struct WebDav {
    http: http::Http,
    /// "https://host:port/base", without a slash at the end.
    base: String,
    /// The path part of `base`, decoded: answers name every entry with it.
    base_path: String,
    user: String,
    password: secrecy::SecretString,
    /// Whether the server knows a folder without the slash at its end. Then a missing name takes one question, not two.
    plain: std::sync::OnceLock<bool>,
}

const ASK: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><propfind xmlns=\"DAV:\"><prop><resourcetype/><getcontentlength/><getlastmodified/><getetag/></prop></propfind>";

impl WebDav {
    /// `address`: "https://cloud.example/remote.php/dav/files/me"
    pub fn new(address: &str, user: &str, password: secrecy::SecretString, tls: Option<tls::Tls>, stall: Duration) -> Result<Self> {
        let url = url::Url::parse(address).map_err(|_| RemoteError::Refused(format!("Not a web address: {address}")))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
            return Err(RemoteError::Refused("The address must start with https:// or http:// and hold no sign-in".into()));
        }
        let path = url.path().trim_end_matches('/').to_owned();
        let base = format!("{}{path}", url.origin().ascii_serialization());
        Ok(Self { http: http::Http::new(tls, stall)?, base, base_path: decode(&path), user: user.to_owned(), password, plain: std::sync::OnceLock::new() })
    }

    fn url(&self, path: &str, dir: bool) -> String {
        format!("{}{}{}", self.base, encode(path, true), if dir && !path.ends_with('/') { "/" } else { "" })
    }

    fn ask(&self, method: &str, url: &str) -> reqwest::RequestBuilder {
        use secrecy::ExposeSecret;
        let request = self.http.client.request(Method::from_bytes(method.as_bytes()).expect("a fixed method name"), url);
        if self.user.is_empty() { request } else { request.basic_auth(&self.user, Some(self.password.expose_secret())) }
    }

    fn entries(&self, path: &str, dir: bool, depth: &str) -> Result<Vec<Entry>> {
        let request = self.ask("PROPFIND", &self.url(path, dir)).header("depth", depth).header("content-type", "application/xml; charset=utf-8").body(ASK);
        let response = self.http.send(request)?;
        if response.status().as_u16() != 207 {
            return Err(refusal(response));
        }
        parse_listing(&self.http.text(response)?, &self.base_path)
    }

    fn change(&self, request: reqwest::RequestBuilder) -> Result<()> {
        finished(&self.http, self.http.send(request)?)
    }
}

fn parse_listing(text: &str, base_path: &str) -> Result<Vec<Entry>> {
    let root = xml::parse(text)?;
    if root.name != "multistatus" {
        return Err(RemoteError::Refused("This address does not answer like a WebDAV folder".into()));
    }
    let mut entries = Vec::new();
    for response in root.all("response") {
        let Some(href) = response.text_of("href") else { continue };
        // A path, or a whole address (IIS).
        let raw = match href.split_once("://") {
            Some((_, rest)) => rest.find('/').map_or("/", |at| &rest[at..]),
            None => href,
        };
        // Split before decoding: "%2F" in a name must not become a folder.
        let parts: Vec<String> = raw.split('/').filter(|p| !p.is_empty()).map(decode).collect();
        if parts.iter().any(|p| p.contains('/') || p == ".." || p == ".") {
            continue;
        }
        let full = format!("/{}", parts.join("/"));
        let Some(path) = full.strip_prefix(base_path).filter(|rest| rest.is_empty() || rest.starts_with('/')) else { continue };
        let props: Vec<&xml::Node> = response
            .all("propstat")
            .filter(|p| p.text_of("status").is_none_or(|s| s.split(' ').nth(1) == Some("200")))
            .filter_map(|p| p.child("prop"))
            .collect();
        let get = |name: &str| props.iter().find_map(|p| p.text_of(name));
        entries.push(Entry {
            name: parts.last().filter(|_| !path.is_empty()).cloned().unwrap_or_default(),
            path: if path.is_empty() { "/".into() } else { path.to_owned() },
            is_link: false,
            is_dir: props.iter().any(|p| p.child("resourcetype").is_some_and(|t| t.child("collection").is_some())),
            size: get("getcontentlength").and_then(|v| v.parse().ok()).unwrap_or(0),
            no_size: get("getcontentlength").is_none_or(|v| v.parse::<u64>().is_err()),
            modified: get("getlastmodified").and_then(http_date),
            tag: get("getetag").map(str::to_owned),
        });
    }
    Ok(entries)
}

fn refusal(response: Response) -> RemoteError {
    let status = response.status();
    let why = |text: &str| RemoteError::Refused(text.to_owned());
    match status.as_u16() {
        401 => RemoteError::SignIn("wrong user name or password".into()),
        403 => why("The server does not allow this"),
        404 | 410 => RemoteError::NotFound,
        405 | 501 => why("The server does not offer this here; check that the address is the WebDAV address"),
        409 => why("The folder above does not exist on the server"),
        412 => RemoteError::Exists,
        413 => why("The file is larger than the server accepts"),
        423 => why("The file is locked on the server"),
        507 => why("The server's disk is full"),
        301 | 302 | 307 | 308 => {
            let to = response.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or("another address").to_owned();
            RemoteError::Refused(format!("The server sends this address on to {to}; enter that one in the connection"))
        }
        408 | 425 | 429 | 500 | 502 | 503 | 504 => RemoteError::Temporary(format!("The server answered {status}")),
        _ => RemoteError::Refused(format!("The server answered {status}")),
    }
}

/// 207 on a delete or move lists the parts that failed.
fn finished(http: &http::Http, response: Response) -> Result<()> {
    match response.status().as_u16() {
        207 => {
            let root = xml::parse(&http.text(response)?)?;
            let status = root.all("response").find_map(|r| r.text_of("status")).unwrap_or("a part of it failed");
            Err(RemoteError::Refused(format!("Not everything could be changed: {status}")))
        }
        200..=299 => Ok(()),
        _ => Err(refusal(response)),
    }
}

impl WebDav {
    fn read_version(&self, path: &str, from: u64, len: Option<u64>, version: Option<&str>, sink: Sink) -> Result<Option<String>> {
        // "identity": a packed answer has another length than the file.
        let mut request = self.ask("GET", &self.url(&clean_path(path)?, false)).header("accept-encoding", "identity");
        if from > 0 || len.is_some() {
            request = request.header("range", format!("bytes={from}-{}", len.map_or(String::new(), |n| (from + n - 1).to_string())));
        }
        let response = self.http.send(request)?;
        match response.status().as_u16() {
            200 | 206 => self.http.receive(response, from, len, version, sink),
            416 => Err(RemoteError::NoResume),
            _ => Err(refusal(response)),
        }
    }
}

impl RemoteStore for WebDav {
    fn abilities(&self) -> Abilities {
        Abilities { whole_files_only: false, resume_upload: false, split_download: true, folder_rename_copies: false }
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let dir = clean_path(dir)?;
        let mut entries = self.entries(&dir, true, "1")?;
        // The folder itself is in the answer; without it this is not the listing of `dir`.
        let own = entries.iter().position(|e| e.path == dir).ok_or_else(|| RemoteError::Refused("The server's listing is not the one of this folder".into()))?;
        if !entries.swap_remove(own).is_dir {
            return Err(RemoteError::Refused("This is a file, not a folder".into()));
        }
        entries.retain(|e| parent(&e.path) == dir && e.path != "/");
        Ok(entries)
    }

    fn stat(&self, path: &str) -> Result<Entry> {
        let path = clean_path(path)?;
        let found = match self.entries(&path, false, "0") {
            Err(RemoteError::NotFound) if self.plain.get() == Some(&true) => return Err(RemoteError::NotFound),
            // Some servers know a folder only with the slash.
            Err(RemoteError::Refused(_) | RemoteError::NotFound) => self.entries(&path, true, "0")?,
            other => {
                let found = other?;
                if path != "/" && found.iter().any(|e| e.is_dir) {
                    let _ = self.plain.set(true);
                }
                found
            }
        };
        let mut entry = found.into_iter().find(|e| e.path == path).ok_or(RemoteError::NotFound)?;
        if entry.no_size && !entry.is_dir {
            let response = self.http.send(self.ask("HEAD", &self.url(&path, false)).header("accept-encoding", "identity"))?;
            let size = response.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
            entry.size = size.filter(|_| response.status().as_u16() == 200).ok_or_else(|| RemoteError::Refused("The server gives no file size".into()))?;
            entry.no_size = false;
        }
        Ok(entry)
    }

    fn stat_many(&self, paths: &[String]) -> Vec<Result<Entry>> {
        super::stat_by_folder(self, paths, |folder, _| self.list(folder))
    }

    /// The question before the file is left out: its answer has all of that in its head. The one after it stays, because
    /// some servers go on sending while the file is replaced.
    fn read_whole(&self, path: &str, sink: Sink) -> Option<Result<Entry>> {
        let mut get = || {
            let path = clean_path(path)?;
            let response = self.http.send(self.ask("GET", &self.url(&path, false)).header("accept-encoding", "identity"))?;
            match response.status().as_u16() {
                200 => {}
                401 | 404 => return Err(refusal(response)),
                // The usual way finds out what is wrong.
                _ => return Ok(None),
            }
            let get = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
            let (Some(size), Some(modified)) = (response.content_length(), get("last-modified").and_then(|t| http_date(&t))) else { return Ok(None) };
            let tag = self.http.receive(response, 0, None, None, sink)?;
            let entry = self.stat(&path)?;
            let same_tag = tag.is_none() || entry.tag.as_deref().is_none_or(|t| Some(t.trim_start_matches("W/")) == tag.as_deref());
            Ok(((entry.is_dir, entry.size, entry.modified) == (false, size, Some(modified)) && same_tag).then_some(entry))
        };
        get().transpose()
    }

    fn read(&self, path: &str, from: u64, len: Option<u64>, sink: Sink) -> Result<Option<String>> {
        if len == Some(0) { Ok(None) } else { self.read_version(path, from, len, None, sink) }
    }

    fn read_rest(&self, path: &str, from: u64, tag: &str, sink: Sink) -> Result<()> {
        self.read_version(path, from, None, Some(tag), sink).map(drop)
    }
    fn write(&self, path: &str, size: u64, source: &mut dyn Read) -> Result<Option<String>> {
        let request = self.ask("PUT", &self.url(&not_root(path)?, false)).header("content-type", "application/octet-stream");
        finished(&self.http, self.http.send_body(request, size, source)?).map(|()| None)
    }

    fn make_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        match self.change(self.ask("MKCOL", &self.url(&path, true))) {
            // 405 is the answer for a name in use, and also for "no WebDAV here".
            Err(RemoteError::Refused(why)) => if self.stat(&path).is_ok() { Err(RemoteError::Exists) } else { Err(RemoteError::Refused(why)) },
            Ok(()) => {
                self.plain.get_or_init(|| self.entries(&path, false, "0").is_ok_and(|found| found.iter().any(|e| e.is_dir)));
                Ok(())
            }
            other => other,
        }
    }

    fn delete_file(&self, path: &str) -> Result<()> {
        self.change(self.ask("DELETE", &self.url(&not_root(path)?, false)))
    }

    fn delete_dir(&self, path: &str) -> Result<()> {
        self.change(self.ask("DELETE", &self.url(&not_root(path)?, true)))
    }

    fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        let (from, to) = (not_root(from)?, not_root(to)?);
        if from == to {
            return Ok(());
        }
        let request = self.ask("MOVE", &self.url(&from, false)).header("destination", self.url(&to, false)).header("overwrite", if replace { "T" } else { "F" });
        self.change(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(items: &[(&str, bool)]) -> String {
        let one = |(href, dir): &(&str, bool)| format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype>{}</d:resourcetype><d:getcontentlength>5</d:getcontentlength><d:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>", if *dir { "<d:collection/>" } else { "" });
        format!("<d:multistatus xmlns:d=\"DAV:\">{}</d:multistatus>", items.iter().map(one).collect::<String>())
    }

    #[test]
    fn a_listing_gives_the_paths_below_the_address() {
        let text = answer(&[("/dav/me%20x/", true), ("/dav/me%20x/a%20%26%20b.txt", false), ("https://h/dav/me%20x/dir/", true), ("/dav/me%20x/evil%2F..%2Fup", false), ("/dav/me%20xy/other", false)]);
        let got = parse_listing(&text, "/dav/me x").unwrap();
        let short: Vec<_> = got.iter().map(|e| (e.path.as_str(), e.name.as_str(), e.is_dir)).collect();
        assert_eq!(short, [("/", "", true), ("/a & b.txt", "a & b.txt", false), ("/dir", "dir", true)]);
        assert_eq!((got[1].size, got[1].modified, got[1].tag.clone()), (5, Some(784111777), None));
        let silent = parse_listing(&text.replace("<d:getcontentlength>5</d:getcontentlength>", ""), "/dav/me x").unwrap();
        assert!(!got[1].no_size && silent[1].no_size, "no size is not an empty file");
    }

    #[test]
    fn a_small_part_never_gets_a_huge_answer() {
        let port = super::super::test_server(|_, _| ("206 Partial Content\r\nContent-Range: bytes 0-99/100".into(), vec![7; 100]));
        let dav = WebDav::new(&format!("http://127.0.0.1:{port}"), "", String::new().into(), None, Duration::from_secs(5)).unwrap();
        let mut got = 0;
        assert_eq!(dav.read("/x", 0, Some(8), &mut |part| { got += part.len(); Ok(()) }), Err(RemoteError::NoResume));
        assert_eq!(got, 0);
    }

    #[test]
    fn a_whole_file_comes_with_one_question_after_it() {
        for (now, whole) in [(5, true), (6, false)] {
            let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = std::sync::Arc::clone(&asked);
            let port = super::super::test_server(move |head, _| {
                log.lock().unwrap().push(head.split(' ').next().unwrap().to_owned());
                if head.starts_with("GET") {
                    ("200 OK\r\nLast-Modified: Sun, 06 Nov 1994 08:49:37 GMT".into(), vec![7; 5])
                } else {
                    ("207 Multi-Status".into(), answer(&[("/x", false)]).replace("length>5<", &format!("length>{now}<")).into_bytes())
                }
            });
            let dav = WebDav::new(&format!("http://127.0.0.1:{port}"), "", String::new().into(), None, Duration::from_secs(5)).unwrap();
            let mut got = Vec::new();
            let entry = dav.read_whole("/x", &mut |part| { got.extend_from_slice(part); Ok(()) });
            assert_eq!((entry.is_some(), got), (whole, vec![7; 5]), "a file that changed meanwhile is asked for again");
            assert_eq!(*asked.lock().unwrap(), ["GET", "PROPFIND"]);
        }
    }

    #[test]
    fn missing_names_take_one_question_and_many_names_one_listing() {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&asked);
        let port = super::super::test_server(move |head, _| {
            let mut words = head.split(' ');
            let (method, path) = (words.next().unwrap().to_owned(), words.next().unwrap().to_owned());
            log.lock().unwrap().push(format!("{method} {path}"));
            match (method.as_str(), path.as_str()) {
                ("MKCOL", _) => ("201 Created".into(), Vec::new()),
                (_, "/d/") if head.contains("depth: 1") => ("207 Multi-Status".into(), answer(&[("/d/", true), ("/d/f3", false), ("/d/sub/", true)]).into_bytes()),
                (_, "/d" | "/d/") => ("207 Multi-Status".into(), answer(&[("/d/", true)]).into_bytes()),
                _ => ("404 Not Found".into(), Vec::new()),
            }
        });
        let new = || WebDav::new(&format!("http://127.0.0.1:{port}"), "", String::new().into(), None, Duration::from_secs(5)).unwrap();
        let said = || std::mem::take(&mut *asked.lock().unwrap());
        let dav = new();
        assert_eq!((dav.stat("/d/x"), said()), (Err(RemoteError::NotFound), vec!["PROPFIND /d/x".to_owned(), "PROPFIND /d/x/".into()]), "nothing is known yet");
        dav.make_dir("/d").unwrap();
        dav.make_dir("/d").unwrap();
        assert_eq!(said(), ["MKCOL /d/", "PROPFIND /d", "MKCOL /d/"]);
        assert_eq!((dav.stat("/d/x"), said()), (Err(RemoteError::NotFound), vec!["PROPFIND /d/x".to_owned()]));
        let mut paths: Vec<String> = (0..40).map(|n| format!("/d/f{n}")).collect();
        paths.extend(["/d/sub".into(), "/other/x".into(), "/d/../up".into()]);
        let found = new().stat_many(&paths);
        assert_eq!(said().iter().filter(|q| q.contains("/d")).count(), 1);
        assert!(found[3].as_ref().is_ok_and(|e| !e.is_dir && e.size == 5) && found[40].as_ref().is_ok_and(|e| e.is_dir));
        assert!(found.iter().enumerate().all(|(n, e)| matches!(n, 3 | 40 | 42) || *e == Err(RemoteError::NotFound)));
        assert!(matches!(found[42], Err(RemoteError::Refused(_))), "a path that climbs is refused");
    }

    #[test]
    fn a_listing_without_sizes_does_not_mean_that_nothing_is_there() {
        let port = super::super::test_server(|head, _| {
            let path = head.split(' ').nth(1).unwrap().to_owned();
            if head.starts_with("HEAD") {
                return ("200 OK".into(), vec![0; 9]);
            }
            let names: Vec<_> = if path == "/d/" { (0..40).map(|n| format!("/d/f{n}")).chain(["/d/".into()]).collect() } else { vec![path] };
            let items: Vec<_> = names.iter().map(|name| (name.as_str(), name == "/d/")).collect();
            ("207 Multi-Status".into(), answer(&items).replace("<d:getcontentlength>5</d:getcontentlength>", "").into_bytes())
        });
        let dav = WebDav::new(&format!("http://127.0.0.1:{port}"), "", String::new().into(), None, Duration::from_secs(5)).unwrap();
        let paths: Vec<String> = (0..41).map(|n| format!("/d/f{n}")).collect();
        let found = dav.stat_many(&paths[..40]);
        assert!(found.iter().all(|e| e.as_ref().is_ok_and(|e| e.size == 9)), "{found:?}");
    }

    #[test]
    fn a_web_page_is_not_an_empty_folder() {
        assert!(parse_listing("<html><body/></html>", "").is_err());
    }

    #[test]
    fn the_address_holds_no_sign_in() {
        let new = |a: &str| WebDav::new(a, "u", "p".to_owned().into(), None, Duration::from_secs(5));
        assert!(new("https://u:p@h/").is_err() && new("ftp://h/").is_err() && new("nonsense").is_err());
        let dav = new("https://h:8443/remote.php/dav/").unwrap();
        assert_eq!(dav.url("/a b", true), "https://h:8443/remote.php/dav/a%20b/");
    }
}
