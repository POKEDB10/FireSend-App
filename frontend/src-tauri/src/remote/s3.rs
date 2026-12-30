//! S3 and everything that speaks it: AWS, Cloudflare R2, Backblaze B2, Wasabi, MinIO, Garage, NAS boxes.
//! Paths are "/bucket/key": the top folder lists the buckets, so one connection reaches all of them.

use super::{clean_path, encode, http, not_root, parent, tls, xml, Abilities, Entry, RemoteError, RemoteStore, Result, Sink};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

/// S3 takes 10,000 parts of at least 5 MiB.
const PART: u64 = 8 << 20;
const PARTS_AT_ONCE: usize = 6;
/// One request copies at most this much.
const COPY_MAX: u64 = 5 << 30;

pub struct S3 {
    http: http::Http,
    scheme: String,
    host: String,
    /// From the address; corrected once by the server's own answer.
    region: Mutex<String>,
    key: String,
    secret: secrecy::SecretString,
    /// The bucket is part of the host name (AWS) instead of the path (nearly everyone else).
    bucket_in_host: bool,
}

fn hmac(key: &[u8], text: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 { block[..32].copy_from_slice(&Sha256::digest(key)) } else { block[..key.len()].copy_from_slice(key) }
    let inner = Sha256::new().chain_update(block.map(|b| b ^ 0x36)).chain_update(text).finalize();
    Sha256::new().chain_update(block.map(|b| b ^ 0x5c)).chain_update(inner).finalize().into()
}

/// AWS Signature Version 4. `headers`: lower-case names, sorted, "host" included. `query`: encoded and sorted.
#[allow(clippy::too_many_arguments)]
fn signature(method: &str, path: &str, query: &str, headers: &[(String, String)], payload: &str, time: &str, region: &str, key: &str, secret: &str) -> String {
    let names = headers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(n, v)| format!("{n}:{}\n", v.trim())).collect();
    let request = format!("{method}\n{path}\n{query}\n{lines}\n{names}\n{payload}");
    let scope = format!("{}/{region}/s3/aws4_request", &time[..8]);
    let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", hex::encode(Sha256::digest(request)));
    let day = [&time.as_bytes()[..8], region.as_bytes(), b"s3", b"aws4_request", text.as_bytes()].iter().fold(format!("AWS4{secret}").into_bytes(), |k, part| hmac(&k, part).to_vec());
    format!("AWS4-HMAC-SHA256 Credential={key}/{scope}, SignedHeaders={names}, Signature={}", hex::encode(day))
}

/// "s3.eu-central-1.amazonaws.com" and the like name it; a server of one's own mostly takes the default.
fn region_of(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    if host.ends_with(".r2.cloudflarestorage.com") {
        return "auto".into();
    }
    match labels[..] {
        ["s3", region, _, ..] if labels.len() > 3 && region.contains('-') => region.into(),
        [region, "digitaloceanspaces", "com"] => region.into(),
        [first, ..] if labels.len() > 2 && first.starts_with("s3-") => first[3..].into(),
        _ => "us-east-1".into(),
    }
}

fn split(path: &str) -> (&str, &str) {
    let path = path.trim_start_matches('/');
    path.split_once('/').unwrap_or((path, ""))
}

impl S3 {
    /// `endpoint`: "https://s3.eu-central-1.amazonaws.com", "http://nas:9000"
    pub fn new(endpoint: &str, region: &str, key: &str, secret: secrecy::SecretString, tls: Option<tls::Tls>, stall: Duration) -> Result<Self> {
        let url = url::Url::parse(endpoint).map_err(|_| RemoteError::Refused(format!("Not a web address: {endpoint}")))?;
        let host = url.host_str().filter(|_| matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none());
        let Some(host) = host.filter(|_| matches!(url.path(), "" | "/")) else {
            return Err(RemoteError::Refused("The address must be https://server or http://server, without a bucket or sign-in".into()));
        };
        let bucket_in_host = host.ends_with(".amazonaws.com");
        Ok(Self {
            http: http::Http::new(tls, stall)?,
            scheme: url.scheme().to_owned(),
            host: url.port().map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
            region: Mutex::new(if region.trim().is_empty() { region_of(host) } else { region.trim().to_owned() }),
            key: key.to_owned(),
            secret,
            bucket_in_host,
        })
    }

    fn request(&self, method: &str, path: &str, query: &[(&str, &str)], extra: &[(&str, String)], payload: &str) -> reqwest::RequestBuilder {
        let (bucket, key) = split(path);
        // A bucket with a dot does not fit the certificate of "*.s3.amazonaws.com", and one with "?" or "/" in its name
        // would lead to another server.
        let (host, place) = if self.bucket_in_host && !bucket.is_empty() && bucket.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            (format!("{bucket}.{}", self.host), format!("/{}", encode(key, true)))
        } else {
            (self.host.clone(), encode(path, true))
        };
        let mut query: Vec<String> = query.iter().map(|(n, v)| format!("{}={}", encode(n, false), encode(v, false))).collect();
        query.sort_unstable();
        let query = query.join("&");
        let time = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut headers: Vec<(String, String)> = extra.iter().map(|(n, v)| ((*n).to_owned(), v.clone())).collect();
        headers.extend([("host".to_owned(), host.clone()), ("x-amz-content-sha256".to_owned(), payload.to_owned()), ("x-amz-date".to_owned(), time.clone())]);
        headers.sort_unstable();
        let region = self.region.lock().map(|r| r.clone()).unwrap_or_default();
        let sign = signature(method, &place, &query, &headers, payload, &time, &region, &self.key, self.secret.expose_secret());
        let address = format!("{}://{host}{place}{}{query}", self.scheme, if query.is_empty() { "" } else { "?" });
        let mut request = self.http.client.request(method.parse().expect("a fixed method name"), address).header("authorization", sign);
        for (name, value) in headers.iter().filter(|(n, _)| n != "host") {
            request = request.header(name, value);
        }
        request
    }

    fn call(&self, method: &str, path: &str, query: &[(&str, &str)], extra: &[(&str, String)], body: Vec<u8>) -> Result<reqwest::Response> {
        let payload = hex::encode(Sha256::digest(&body));
        let mut request = self.request(method, path, query, extra, &payload);
        if matches!(method, "PUT" | "POST") {
            request = request.header("content-length", body.len()).body(body);
        }
        let response = self.http.send(request)?;
        if response.status().is_success() { Ok(response) } else { Err(self.refusal(response)) }
    }

    /// The same request again after a short wait, while the problem is one that passes.
    fn call_again(&self, method: &str, path: &str, query: &[(&str, &str)], extra: &[(&str, String)], body: &[u8]) -> Result<reqwest::Response> {
        self.call_checked(method, path, query, extra, body, &mut || Ok(()))
    }

    /// `call_again` with a look right before each try. A look is all that a server without conditions offers, and the one
    /// before the first try is no longer true for the second.
    fn call_checked(&self, method: &str, path: &str, query: &[(&str, &str)], extra: &[(&str, String)], body: &[u8], look: &mut dyn FnMut() -> Result<()>) -> Result<reqwest::Response> {
        let mut tries = 0;
        loop {
            look()?;
            match self.call(method, path, query, extra, body.to_vec()) {
                Err(RemoteError::Temporary(_)) if tries < 3 => {
                    std::thread::sleep(Duration::from_millis(300 << tries));
                    tries += 1;
                }
                other => return other,
            }
        }
    }

    fn refusal(&self, response: reqwest::Response) -> RemoteError {
        let status = response.status().as_u16();
        let bucket_region = response.headers().get("x-amz-bucket-region").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
        let answer = self.http.text(response).ok().and_then(|text| xml::parse(&text).ok());
        let get = |name: &str| answer.as_ref().and_then(|a| a.text_of(name)).unwrap_or("").to_owned();
        // A wrong region is no user's problem: the server names the right one.
        let right = [bucket_region, get("Region")].into_iter().find(|r| !r.is_empty());
        if let (400 | 301 | 403, Some(right), Ok(mut region)) = (status, right, self.region.lock()) {
            if *region != right {
                *region = right;
                return RemoteError::Temporary("The server uses another region".into());
            }
        }
        refused(status, &get("Code"), &get("Message"))
    }

    fn read_version(&self, path: &str, from: u64, len: Option<u64>, version: Option<&str>, sink: Sink) -> Result<Option<String>> {
        let mut extra = vec![("accept-encoding", "identity".to_owned())];
        if from > 0 || len.is_some() {
            extra.push(("range", format!("bytes={from}-{}", len.map_or(String::new(), |n| (from + n - 1).to_string()))));
        }
        match self.call("GET", &not_root(path)?, &[], &extra, Vec::new()) {
            Ok(response) => self.http.receive(response, from, len, version, sink),
            Err(RemoteError::Refused(why)) if why.contains("416") => Err(RemoteError::NoResume),
            Err(err) => Err(err),
        }
    }

    /// Every object below a prefix, or one level of it.
    fn walk(&self, bucket: &str, prefix: &str, one_level: bool, mut each: impl FnMut(Entry) -> Result<bool>) -> Result<()> {
        let mut more = String::new();
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix), ("encoding-type", "url"), ("max-keys", "1000")];
            if one_level {
                query.push(("delimiter", "/"));
            }
            if !more.is_empty() {
                query.push(("continuation-token", &more));
            }
            let text = self.http.text(self.call_again("GET", &format!("/{bucket}"), &query, &[], &[])?)?;
            let page = page(&text, bucket, prefix)?;
            for entry in page.0 {
                if !each(entry)? {
                    return Ok(());
                }
            }
            match page.1 {
                Some(next) if next != more => more = next,
                Some(_) => return Err(RemoteError::Temporary("The server repeats the same part of the listing".into())),
                None => return Ok(()),
            }
        }
    }

    fn head(&self, path: &str) -> Result<Entry> {
        described(path, &self.call_again("HEAD", path, &[], &[], &[])?)
    }

    /// Whether anything is in the folder `key`, its own mark included.
    fn has_below(&self, bucket: &str, key: &str) -> Result<bool> {
        Ok(self.first_key(bucket, &format!("{key}/"))?.is_some())
    }

    /// The first key that begins like this.
    fn first_key(&self, bucket: &str, prefix: &str) -> Result<Option<String>> {
        let text = self.http.text(self.call_again("GET", &format!("/{bucket}"), &[("list-type", "2"), ("prefix", prefix), ("max-keys", "1")], &[], &[])?)?;
        Ok(xml::parse(&text)?.child("Contents").map(|found| found.text_of("Key").unwrap_or("").to_owned()))
    }

    /// `new`: only while nothing has the name `to`, where the server knows that condition.
    fn copy(&self, from: &str, to: &str, size: u64, tag: Option<&str>, new: bool) -> Result<()> {
        if size > COPY_MAX {
            return Err(RemoteError::Refused("S3 cannot rename a file over 5 GiB in one step".into()));
        }
        let mut extra = vec![("x-amz-copy-source", encode(from, true))];
        extra.extend(tag.map(|tag| ("x-amz-copy-source-if-match", tag.to_owned())));
        let mut answer = Err(RemoteError::Refused(NOT_OFFERED.into()));
        if new {
            let only_new = [extra.clone(), vec![("if-none-match", "*".to_owned())]].concat();
            answer = self.call_again("PUT", to, &[], &only_new, &[]);
        }
        if matches!(&answer, Err(err) if unknown_condition(err)) {
            answer = self.call_checked("PUT", to, &[], &extra, &[], &mut || if new { self.still_free(to) } else { Ok(()) });
        }
        let text = match answer {
            // One answer for both conditions.
            Err(RemoteError::Exists) if new && self.head(to).is_ok() => return Err(RemoteError::Exists),
            Err(RemoteError::Exists) => return Err(RemoteError::Temporary("The file changed on the server while it was renamed".into())),
            answer => self.http.text(answer?)?,
        };
        confirmed(&text, "CopyObjectResult").map(drop)
    }

    /// Instead of the condition "only when nothing has this name".
    fn still_free(&self, path: &str) -> Result<()> {
        match self.head(path) {
            Ok(_) => Err(RemoteError::Exists),
            Err(RemoteError::NotFound) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Deletes what was copied, never a newer version of it.
    fn delete_copied(&self, path: &str, tag: Option<&str>) -> Result<()> {
        let newer = || RemoteError::Refused("The file changed on the server while it was renamed: the newer one is still under the old name".into());
        if let Some(tag) = tag {
            match self.call_again("DELETE", path, &[], &[("if-match", tag.to_owned())], &[]) {
                Err(err) if unknown_condition(&err) => {
                    let look = &mut || if self.head(path)?.tag.as_deref() == Some(tag) { Ok(()) } else { Err(newer()) };
                    return match self.call_checked("DELETE", path, &[], &[], &[], look) {
                        // Gone, only the answer to the try before was lost.
                        Err(RemoteError::NotFound) => Ok(()),
                        done => done.map(drop),
                    };
                }
                Err(RemoteError::Exists) => return Err(newer()),
                done => return done.map(drop),
            }
        }
        self.call_again("DELETE", path, &[], &[], &[]).map(drop)
    }

    /// The step that makes a file appear. `new`: only while nothing has this name, where the server knows that condition.
    fn put(&self, method: &str, path: &str, query: &[(&str, &str)], body: &[u8], source: &mut dyn Read, new: bool) -> Result<reqwest::Response> {
        if new {
            match self.call_again(method, path, query, &[("if-none-match", "*".to_owned())], body) {
                Err(err) if unknown_condition(&err) => {}
                done => return done,
            }
        }
        self.call_checked(method, path, query, &[], body, &mut || {
            if new {
                self.still_free(path)?;
            }
            // The bytes were read a while ago: a transfer that was stopped meanwhile says so here.
            source.read(&mut []).map_err(short).map(drop)
        })
    }

    fn write_file(&self, path: &str, size: u64, source: &mut dyn Read, new: bool) -> Result<Option<String>> {
        let path = not_root(path)?;
        if split(&path).1.is_empty() {
            return Err(RemoteError::Refused("Choose a bucket first: files cannot be next to the buckets".into()));
        }
        if size > 2 * PART {
            return self.write_parts(&path, size, source, new);
        }
        let mut bytes = vec![0; size as usize];
        source.read_exact(&mut bytes).map_err(short)?;
        // The signature holds the SHA-256 of the content: the server refuses anything that changed on the way.
        self.put("PUT", &path, &[], &bytes, source, new).map(|r| r.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned))
    }

    fn write_parts(&self, path: &str, size: u64, source: &mut dyn Read, new: bool) -> Result<Option<String>> {
        let part = PART.max(size.div_ceil(9_000));
        let started = xml::parse(&self.http.text(self.call_again("POST", path, &[("uploads", "")], &[], &[])?)?)?;
        let id = started.text_of("UploadId").ok_or_else(|| RemoteError::Refused("The server gave no number for this upload".into()))?.to_owned();
        let result = self.send_parts(path, &id, part, size, source, new);
        if result.is_err() {
            // Parts of an unfinished upload cost money on most servers.
            let _ = self.call_again("DELETE", path, &[("uploadId", &id)], &[], &[]);
        }
        result
    }

    fn send_parts(&self, path: &str, id: &str, part: u64, size: u64, source: &mut dyn Read, new: bool) -> Result<Option<String>> {
        let done: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
        let failed: Mutex<Option<RemoteError>> = Mutex::new(None);
        let has_failed = || failed.lock().is_ok_and(|f| f.is_some());
        let count = size.div_ceil(part);
        std::thread::scope(|scope| {
            // Room for one: with those being sent that is all that is ever in memory.
            let (tx, rx) = crossbeam_channel::bounded::<(u64, Vec<u8>)>(1);
            for _ in 0..PARTS_AT_ONCE.min(count as usize) {
                let rx = rx.clone();
                let (done, failed, has_failed) = (&done, &failed, &has_failed);
                scope.spawn(move || {
                    for (number, bytes) in rx {
                        if has_failed() {
                            continue;
                        }
                        let sent = self.call_again("PUT", path, &[("partNumber", &number.to_string()), ("uploadId", id)], &[], &bytes);
                        let tag = sent.and_then(|r| {
                            r.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned).ok_or_else(|| RemoteError::Refused("The server did not confirm a part".into()))
                        });
                        match tag {
                            Ok(tag) => done.lock().expect("no panic while held").push((number, tag)),
                            Err(err) => { failed.lock().expect("no panic while held").get_or_insert(err); }
                        }
                    }
                });
            }
            drop(rx);
            for number in 1..=count {
                let mut bytes = vec![0; part.min(size - (number - 1) * part) as usize];
                if has_failed() {
                    break;
                }
                if let Err(err) = source.read_exact(&mut bytes) {
                    failed.lock().expect("no panic while held").get_or_insert(short(err));
                    break;
                }
                if tx.send((number, bytes)).is_err() {
                    break;
                }
            }
        });
        if let Some(err) = failed.into_inner().expect("no panic while held") {
            return Err(err);
        }
        let mut done = done.into_inner().expect("no panic while held");
        done.sort_unstable();
        if done.len() as u64 != count {
            return Err(RemoteError::Temporary("Not every part of the file was sent".into()));
        }
        let list: String = done.iter().map(|(n, tag)| format!("<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>", quick_xml::escape::escape(tag.as_str()))).collect();
        let body = format!("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{list}</CompleteMultipartUpload>");
        // The parts took a while since the last read: a transfer that was stopped meanwhile says so here.
        source.read(&mut []).map_err(short)?;
        let answer = confirmed(&self.http.text(self.put("POST", path, &[("uploadId", id)], body.as_bytes(), source, new)?)?, "CompleteMultipartUploadResult")?;
        Ok(answer.text_of("ETag").map(str::to_owned))
    }
}

/// These steps can fail after "200 OK": then the answer is an Error document. Anything but the right one is no success.
/// What the headers of an answer say about its file.
fn described(path: &str, response: &reqwest::Response) -> Result<Entry> {
    let get = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
    let size = get("content-length").and_then(|v| v.parse().ok()).ok_or_else(|| RemoteError::Refused("The server gives no file size".into()))?;
    let name = path.rsplit('/').next().unwrap_or(path).to_owned();
    Ok(Entry { name, path: path.to_owned(), size, modified: get("last-modified").and_then(super::http_date), tag: get("etag").map(str::to_owned), ..Entry::default() })
}

fn confirmed(text: &str, name: &str) -> Result<xml::Node> {
    let answer = xml::parse(text)?;
    match answer.name.as_str() {
        found if found == name => Ok(answer),
        "Error" => Err(refused(500, answer.text_of("Code").unwrap_or(""), answer.text_of("Message").unwrap_or(""))),
        other => Err(RemoteError::Refused(format!("The server did not confirm this step (it answered \"{other}\")"))),
    }
}

fn short(err: std::io::Error) -> RemoteError {
    RemoteError::Stopped(if err.kind() == std::io::ErrorKind::UnexpectedEof { "The file became shorter while it was sent".into() } else { err.to_string() })
}

const NOT_OFFERED: &str = "The server does not offer this";
const BAD_REQUEST: &str = "The server refused it: 400";

/// The server did not understand a condition, so the step may go without it. Every other refusal is a refusal.
fn unknown_condition(err: &RemoteError) -> bool {
    matches!(err, RemoteError::Refused(why) if why.starts_with(NOT_OFFERED) || why.starts_with(BAD_REQUEST))
}

fn refused(status: u16, code: &str, message: &str) -> RemoteError {
    let why = |text: &str| RemoteError::Refused(text.to_owned());
    match (code, status) {
        ("InvalidAccessKeyId", _) => RemoteError::SignIn("the access key is not known".into()),
        ("SignatureDoesNotMatch", _) => RemoteError::SignIn("the secret key is wrong".into()),
        // Garage says it only in the text.
        ("AccessDenied", _) if message.contains("Invalid signature") => RemoteError::SignIn("the secret key is wrong".into()),
        ("AccessDenied", _) if message.contains("No such key") => RemoteError::SignIn("the access key is not known".into()),
        ("RequestTimeTooSkewed", _) => why("The clock of this PC is wrong by more than 15 minutes; S3 needs the right time"),
        ("AuthorizationHeaderMalformed" | "PermanentRedirect" | "IllegalLocationConstraintException", _) => RemoteError::Refused(format!("The region does not fit this bucket: {message}")),
        ("NoSuchKey" | "NoSuchBucket", _) | ("", 404) => RemoteError::NotFound,
        ("AccessDenied", _) | ("", 403) => why("These keys are not allowed to do this"),
        ("PreconditionFailed", _) | (_, 412) => RemoteError::Exists,
        ("NotImplemented", _) | (_, 501) => RemoteError::Refused(format!("{NOT_OFFERED}: {message}")),
        ("ConditionalRequestConflict" | "OperationAborted", _) | ("", 409) => RemoteError::Temporary("Another program is writing this file".into()),
        ("SlowDown" | "InternalError" | "ServiceUnavailable" | "RequestTimeout", _) | (_, 408 | 429 | 500..=599) => RemoteError::Temporary(format!("The server is busy ({status} {code})")),
        _ => RemoteError::Refused(format!("The server refused it: {status} {code} {message}").trim_end().to_owned()),
    }
}

/// One page of a listing and the mark of the next one.
fn page(text: &str, bucket: &str, prefix: &str) -> Result<(Vec<Entry>, Option<String>)> {
    let root = xml::parse(text)?;
    if root.name != "ListBucketResult" {
        return Err(RemoteError::Refused("This address does not answer like an S3 server".into()));
    }
    let encoded = root.text_of("EncodingType") == Some("url");
    let name_of = |raw: &str| if encoded { super::decode(&raw.replace('+', "%20")) } else { raw.to_owned() };
    let mut entries = Vec::new();
    let mut add = |key: String, is_dir: bool, node: &xml::Node| {
        let below = key.strip_prefix(prefix).unwrap_or("").trim_end_matches('/');
        let name = below.rsplit('/').next().unwrap_or("").to_owned();
        // "folder/" stands for the folder itself. Keys like "a//b" or "../x" are no paths: they are left out.
        if below.is_empty() || below.split('/').any(|p| matches!(p, "" | "." | "..")) {
            return;
        }
        entries.push(Entry {
            path: format!("/{bucket}/{}", key.trim_end_matches('/')),
            name,
            is_dir,
            is_link: false,
            no_size: !is_dir && node.text_of("Size").is_none_or(|v| v.parse::<u64>().is_err()),
            size: node.text_of("Size").and_then(|v| v.parse().ok()).unwrap_or(0),
            modified: node.text_of("LastModified").and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok()).map(|t| t.timestamp()),
            tag: node.text_of("ETag").map(str::to_owned),
        });
    };
    for node in root.all("CommonPrefixes") {
        if let Some(key) = node.child("Prefix") {
            add(name_of(&key.text), true, node);
        }
    }
    for node in root.all("Contents") {
        if let Some(key) = node.child("Key") {
            let key = name_of(&key.text);
            let is_dir = key.ends_with('/');
            add(key, is_dir, node);
        }
    }
    let next = (root.text_of("IsTruncated") == Some("true")).then(|| root.text_of("NextContinuationToken").map(str::to_owned));
    match next {
        Some(None) => Err(RemoteError::Temporary("The server's listing is cut off without a mark to go on".into())),
        other => Ok((entries, other.flatten())),
    }
}

impl RemoteStore for S3 {
    fn abilities(&self) -> Abilities {
        Abilities { whole_files_only: true, resume_upload: false, split_download: true, folder_rename_copies: true }
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let dir = clean_path(dir)?;
        if dir == "/" {
            let root = xml::parse(&self.http.text(self.call_again("GET", "/", &[], &[], &[])?)?)?;
            let buckets = root.child("Buckets").ok_or_else(|| RemoteError::Refused("This address does not answer like an S3 server".into()))?;
            return Ok(buckets
                .all("Bucket")
                .filter_map(|b| b.text_of("Name"))
                .map(|name| Entry { name: name.to_owned(), path: format!("/{name}"), is_dir: true, ..Entry::default() })
                .collect());
        }
        let (bucket, key) = split(&dir);
        let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
        let mut all: Vec<Entry> = Vec::new();
        let mut itself = key.is_empty();
        self.walk(bucket, &prefix, true, |entry| {
            // One level: a deeper name here would be shown, and deleted, as if it were in this folder.
            if parent(&entry.path) == dir {
                all.push(entry);
            }
            Ok(true)
        })?;
        itself |= !all.is_empty();
        // An empty answer is an empty folder only when its mark exists.
        if !itself {
            self.call_again("HEAD", &format!("{dir}/"), &[], &[], &[])?;
        }
        // A file and a folder may share one name here; the folder is shown, the file under it stays as it is.
        let dirs: std::collections::HashSet<String> = all.iter().filter(|e| e.is_dir).map(|e| e.name.clone()).collect();
        all.retain(|e| e.is_dir || !dirs.contains(&e.name));
        Ok(all)
    }

    fn stat(&self, path: &str) -> Result<Entry> {
        let path = clean_path(path)?;
        let (bucket, key) = split(&path);
        let dir = |name: &str| Entry { name: name.to_owned(), path: path.clone(), is_dir: true, ..Entry::default() };
        if key.is_empty() {
            if !bucket.is_empty() {
                self.call_again("HEAD", &path, &[], &[], &[])?;
            }
            return Ok(dir(bucket));
        }
        match self.head(&path) {
            Err(RemoteError::NotFound) if self.has_below(bucket, key)? => Ok(dir(key.rsplit('/').next().unwrap_or(key))),
            other => other,
        }
    }

    /// Only for new names: some servers list what was written a moment ago late, and the folder's own answer is not the file's.
    fn stat_new(&self, paths: &[String]) -> Vec<Result<Entry>> {
        super::stat_by_folder(self, paths, |folder, files| {
            let (bucket, key) = split(folder);
            let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
            let (mut all, mut seen) = (Vec::new(), 0);
            // A page has 1,000 names. In a folder of a million the questions about a few files are quicker.
            let most = files.len() * 100;
            let listed = !bucket.is_empty() && self.walk(bucket, &prefix, true, |entry| {
                seen += 1;
                if files.contains(entry.path.as_str()) {
                    all.push(entry);
                }
                Ok(seen <= most)
            }).is_ok();
            if !listed || seen > most {
                return Err(RemoteError::Refused("Not worth a listing".into()));
            }
            // As `stat`: where a file and a folder share a name, the file.
            all.sort_by_key(|entry| !entry.is_dir);
            Ok(all)
        })
    }

    fn shown(&self, path: &str) -> Result<Entry> {
        let path = clean_path(path)?;
        let (bucket, key) = split(&path);
        if key.is_empty() {
            return self.stat(&path);
        }
        // Both at once: a new name needs both answers.
        let (below, file) = std::thread::scope(|scope| {
            let below = scope.spawn(|| self.has_below(bucket, key));
            let file = self.head(&path);
            (below.join().unwrap_or_else(|_| Err(RemoteError::Temporary("Looking at the file failed".into()))), file)
        });
        if below? { Ok(Entry { name: key.rsplit('/').next().unwrap_or(key).to_owned(), path: path.clone(), is_dir: true, ..Entry::default() }) } else { file }
    }

    /// One question for a file and a folder, unless another name begins like this one.
    fn in_use(&self, path: &str) -> Result<bool> {
        let path = clean_path(path)?;
        let (bucket, key) = split(&path);
        let found = if key.is_empty() { None } else { Some(self.first_key(bucket, key)?) };
        match found {
            Some(None) => Ok(false),
            Some(Some(name)) if name.strip_prefix(key).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) => Ok(true),
            _ => match self.shown(&path) {
                Ok(_) => Ok(true),
                Err(RemoteError::NotFound) => Ok(false),
                Err(err) => Err(err),
            },
        }
    }

    fn read_whole(&self, path: &str, sink: Sink) -> Option<Result<Entry>> {
        let mut get = || {
            let path = not_root(path)?;
            let response = self.call("GET", &path, &[], &[("accept-encoding", "identity".to_owned())], Vec::new())?;
            // A part of the file, which nobody asked for: its length is not the file's.
            if response.status().as_u16() == 206 {
                return Ok(None);
            }
            let entry = described(&path, &response)?;
            self.http.receive(response, 0, None, None, sink)?;
            Ok(Some(entry))
        };
        get().transpose()
    }

    fn read(&self, path: &str, from: u64, len: Option<u64>, sink: Sink) -> Result<Option<String>> {
        if len == Some(0) { Ok(None) } else { self.read_version(path, from, len, None, sink) }
    }

    fn read_rest(&self, path: &str, from: u64, tag: &str, sink: Sink) -> Result<()> {
        self.read_version(path, from, None, Some(tag), sink).map(drop)
    }

    fn list_tree(&self, dir: &str) -> Option<Result<Vec<Entry>>> {
        let dir = match clean_path(dir) {
            Ok(dir) if dir != "/" => dir,
            _ => return None,
        };
        let (bucket, key) = split(&dir);
        let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
        let mut all = Vec::new();
        Some(self.walk(bucket, &prefix, false, |entry| {
            all.push(entry);
            Ok(true)
        }).map(|()| all))
    }

    fn write(&self, path: &str, size: u64, source: &mut dyn Read) -> Result<Option<String>> {
        self.write_file(path, size, source, false)
    }

    fn write_new(&self, path: &str, size: u64, source: &mut dyn Read) -> Result<Option<String>> {
        self.write_file(path, size, source, true)
    }

    fn make_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        if split(&path).1.is_empty() {
            return Err(RemoteError::Refused("New buckets are made in the server's own console".into()));
        }
        match self.stat(&path) {
            Ok(_) => Err(RemoteError::Exists),
            Err(RemoteError::NotFound) => self.call_again("PUT", &format!("{path}/"), &[], &[], &[]).map(drop),
            Err(err) => Err(err),
        }
    }

    fn delete_file(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        if split(&path).1.is_empty() {
            return Err(RemoteError::Refused("Buckets are deleted in the server's own console".into()));
        }
        self.call_again("DELETE", &path, &[], &[], &[]).map(drop)
    }

    fn delete_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        let (bucket, key) = split(&path);
        if key.is_empty() {
            return Err(RemoteError::Refused("Buckets are deleted in the server's own console".into()));
        }
        let prefix = format!("{key}/");
        let mut files = Vec::new();
        self.walk(bucket, &prefix, false, |entry| {
            files.push(if entry.is_dir { format!("{}/", entry.path) } else { entry.path });
            Ok(true)
        })?;
        at_once(&files, |file| self.call_again("DELETE", file, &[], &[], &[]).map(drop))?;
        self.call_again("DELETE", &format!("{path}/"), &[], &[], &[]).map(drop)
    }

    /// Only the folder's own mark goes: what arrives in it meanwhile stays, and the folder with it.
    fn delete_empty_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        if split(&path).1.is_empty() || !self.list(&path)?.is_empty() {
            return Err(RemoteError::Refused("The folder is not empty".into()));
        }
        self.call_again("DELETE", &format!("{path}/"), &[], &[], &[]).map(drop)
    }

    fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        let (from, to) = (not_root(from)?, not_root(to)?);
        if from == to {
            return Ok(());
        }
        if parent(&to).starts_with(&format!("{from}/")) || parent(&to) == from {
            return Err(RemoteError::Refused("A folder cannot be moved into itself".into()));
        }
        if !replace {
            match self.stat(&to) {
                Ok(_) => return Err(RemoteError::Exists),
                Err(RemoteError::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
        let what = self.shown(&from)?;
        if !what.is_dir {
            self.copy(&from, &to, what.size, what.tag.as_deref(), !replace)?;
            return self.delete_copied(&from, what.tag.as_deref());
        }
        let (bucket, key) = split(&from);
        let prefix = format!("{key}/");
        let mut files = Vec::new();
        self.walk(bucket, &prefix, false, |entry| {
            files.push((if entry.is_dir { format!("{}/", entry.path) } else { entry.path }, entry.size, entry.tag));
            Ok(true)
        })?;
        // Every copy first: a failure leaves the old folder whole.
        at_once(&files, |(file, size, tag)| self.copy(file, &format!("{to}{}", &file[from.len()..]), *size, tag.as_deref(), !replace))?;
        self.call_again("PUT", &format!("{to}/"), &[], &[], &[])?;
        // Only what was copied: a file that came into the old folder meanwhile stays there.
        at_once(&files, |(file, _, tag)| self.delete_copied(file, tag.as_deref()))?;
        self.call_again("DELETE", &format!("{from}/"), &[], &[], &[]).map(drop)
    }
}

/// The same step for many files, sixteen at a time; the first error ends it.
fn at_once<T: Sync>(files: &[T], step: impl Fn(&T) -> Result<()> + Sync) -> Result<()> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..files.len().min(16) {
            scope.spawn(|| loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(file) = files.get(at) else { return };
                if let Err(err) = step(file) {
                    next.store(files.len(), std::sync::atomic::Ordering::Relaxed);
                    failed.lock().expect("no panic while held").get_or_insert(err);
                }
            });
        }
    });
    failed.into_inner().expect("no panic while held").map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example in Amazon's documentation of Signature Version 4 ("GET Object").
    #[test]
    fn the_signature_is_the_one_from_amazons_example() {
        let empty = hex::encode(Sha256::digest(b""));
        let headers = [("host", "examplebucket.s3.amazonaws.com"), ("range", "bytes=0-9"), ("x-amz-content-sha256", empty.as_str()), ("x-amz-date", "20130524T000000Z")].map(|(n, v)| (n.to_owned(), v.to_owned()));
        let got = signature("GET", "/test.txt", "", &headers, &empty, "20130524T000000Z", "us-east-1", "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY");
        assert!(got.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"), "{got}");
    }

    #[test]
    fn a_listing_shows_folders_and_files_and_leaves_out_what_is_no_path() {
        let text = "<ListBucketResult><EncodingType>url</EncodingType><IsTruncated>true</IsTruncated><NextContinuationToken>n1</NextContinuationToken>\
            <CommonPrefixes><Prefix>a/dir+x/</Prefix></CommonPrefixes>\
            <Contents><Key>a/</Key><Size>0</Size></Contents><Contents><Key>a/%C3%A4%2B1.txt</Key><Size>7</Size><LastModified>1994-11-06T08:49:37.000Z</LastModified><ETag>&quot;e&quot;</ETag></Contents>\
            <Contents><Key>a//hidden</Key><Size>1</Size></Contents><Contents><Key>a/..</Key><Size>1</Size></Contents></ListBucketResult>";
        let (entries, next) = page(text, "b", "a/").unwrap();
        let short: Vec<_> = entries.iter().map(|e| (e.path.as_str(), e.name.as_str(), e.is_dir, e.size)).collect();
        assert_eq!(short, [("/b/a/dir x", "dir x", true, 0), ("/b/a/ä+1.txt", "ä+1.txt", false, 7)]);
        assert_eq!((entries[1].modified, entries[1].tag.as_deref(), next.as_deref()), (Some(784111777), Some("\"e\""), Some("n1")));
    }

    /// A server on this PC and the requests it got, as "METHOD /path?query", with " new" or " if" for a condition.
    fn server(answer: impl Fn(&str) -> (String, Vec<u8>) + Send + Sync + 'static) -> (S3, std::sync::Arc<Mutex<Vec<String>>>) {
        let said = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&said);
        let port = super::super::test_server(move |head, _| {
            let asked = head.lines().next().unwrap().trim_end_matches(" HTTP/1.1").to_owned();
            let head = head.to_ascii_lowercase();
            let asked = format!("{asked}{}{}", if head.contains("if-none-match: *") { " new" } else { "" }, if head.contains("\r\nif-match:") { " if" } else { "" });
            log.lock().unwrap().push(asked.clone());
            answer(&asked)
        });
        (S3::new(&format!("http://127.0.0.1:{port}"), "", "k", "s".to_owned().into(), None, Duration::from_secs(5)).unwrap(), said)
    }

    fn deletes(said: &Mutex<Vec<String>>) -> Vec<String> {
        said.lock().unwrap().iter().filter(|s| s.starts_with("DELETE")).cloned().collect()
    }

    #[test]
    fn a_bucket_name_never_leads_to_another_server() {
        let s3 = S3::new("https://s3.eu-central-1.amazonaws.com", "", "k", "s".to_owned().into(), None, Duration::from_secs(5)).unwrap();
        for (path, host) in [("/my-bucket/a", "my-bucket.s3.eu-central-1.amazonaws.com"), ("/evil?x/a", "s3.eu-central-1.amazonaws.com"), ("/evil#x", "s3.eu-central-1.amazonaws.com"), ("/evil:1@x/a", "s3.eu-central-1.amazonaws.com")] {
            assert_eq!(s3.request("GET", path, &[], &[], "x").build().unwrap().url().host_str(), Some(host), "{path}");
        }
    }

    #[test]
    fn a_name_that_was_taken_meanwhile_is_left_alone() {
        let (s3, _) = server(|asked| (if asked.ends_with("new") { "412 Precondition Failed" } else { "200 OK" }.into(), Vec::new()));
        assert_eq!(s3.write_new("/b/x", 1, &mut &b"1"[..]), Err(RemoteError::Exists));
        assert_eq!(s3.write("/b/x", 1, &mut &b"1"[..]), Ok(None));
        // A server that does not know the question still gets the file, after one more look.
        for there in [false, true] {
            let (s3, said) = server(move |asked| (match asked {
                _ if asked.ends_with("new") => "501 Not Implemented",
                _ if asked.starts_with("HEAD") && !there => "404 Not Found",
                _ => "200 OK",
            }.into(), Vec::new()));
            assert_eq!(s3.write_new("/b/x", 1, &mut &b"1"[..]), if there { Err(RemoteError::Exists) } else { Ok(None) });
            assert_eq!(said.lock().unwrap().iter().any(|s| s == "PUT /b/x"), !there);
        }
        // One that refuses it for another reason is not asked without the condition.
        let (s3, said) = server(|asked| (if asked.ends_with("new") { "403 Forbidden" } else { "200 OK" }.into(), Vec::new()));
        assert!(s3.write_new("/b/x", 1, &mut &b"1"[..]).is_err());
        assert_eq!(*said.lock().unwrap(), ["PUT /b/x new"]);
    }

    /// Somebody made "/b/new" after the look.
    #[test]
    fn a_rename_leaves_what_just_took_the_new_name() {
        let looked = std::sync::atomic::AtomicBool::new(false);
        let (s3, said) = server(move |asked| match asked {
            "HEAD /b/new" if !looked.swap(true, std::sync::atomic::Ordering::Relaxed) => ("404 Not Found".into(), Vec::new()),
            _ if asked.starts_with("HEAD") => ("200 OK\r\nETag: \"1\"".into(), vec![0; 3]),
            _ if asked.starts_with("GET") => ("200 OK".into(), b"<ListBucketResult/>".to_vec()),
            "PUT /b/new new" => ("412 Precondition Failed".into(), Vec::new()),
            _ => ("200 OK".into(), b"<CopyObjectResult/>".to_vec()),
        });
        assert_eq!(s3.rename("/b/old", "/b/new", false), Err(RemoteError::Exists));
        assert!(deletes(&said).is_empty() && !said.lock().unwrap().iter().any(|s| s == "PUT /b/new"));
    }

    /// An answer nobody expects says nothing about the condition: the newer file stays.
    #[test]
    fn a_conflict_never_drops_the_condition() {
        let (s3, said) = server(|asked| match asked {
            "HEAD /b/new" => ("404 Not Found".into(), Vec::new()),
            _ if asked.starts_with("HEAD") => ("200 OK\r\nETag: \"1\"".into(), vec![0; 3]),
            _ if asked.starts_with("GET") => ("200 OK".into(), b"<ListBucketResult/>".to_vec()),
            _ if asked.starts_with("PUT") => ("200 OK".into(), b"<CopyObjectResult/>".to_vec()),
            _ => ("409 Conflict".into(), Vec::new()),
        });
        assert!(s3.rename("/b/old", "/b/new", false).is_err());
        assert!(deletes(&said).iter().all(|s| s.ends_with(" if")), "{said:?}");
    }

    #[test]
    fn a_name_is_looked_up_with_one_question() {
        for (first, in_use, questions) in [("", false, 1), ("x", true, 1), ("x/f", true, 1), ("x.txt", false, 3), ("x-1", true, 3)] {
            let (s3, said) = server(move |asked| match asked {
                _ if asked.starts_with("HEAD") => (if first == "x-1" { "200 OK" } else { "404 Not Found" }.into(), Vec::new()),
                _ if asked.contains("%2F&") || asked.contains("x%2F") || asked.contains("x/") || first.is_empty() => ("200 OK".into(), b"<ListBucketResult/>".to_vec()),
                _ => ("200 OK".into(), format!("<ListBucketResult><Contents><Key>{first}</Key><Size>1</Size></Contents></ListBucketResult>").into_bytes()),
            });
            assert_eq!((s3.in_use("/b/x"), said.lock().unwrap().len()), (Ok(in_use), questions), "{first}");
        }
    }

    #[test]
    fn many_files_of_one_folder_are_looked_up_with_one_listing() {
        let long = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let endless = std::sync::Arc::clone(&long);
        let (s3, said) = server(move |asked| {
            if asked.starts_with("HEAD") {
                return (if asked.contains("/f3") { "200 OK" } else { "404 Not Found" }.into(), Vec::new());
            }
            let more = if endless.load(std::sync::atomic::Ordering::SeqCst) {
                let from = asked.split("continuation-token=").nth(1).map_or(0, |n| n.split('&').next().unwrap().parse::<usize>().unwrap());
                let names: String = (from..from + 1000).map(|n| format!("<Contents><Key>d/z{n}</Key><Size>1</Size></Contents>")).collect();
                format!("{names}<IsTruncated>true</IsTruncated><NextContinuationToken>{}</NextContinuationToken>", from + 1000)
            } else {
                String::new()
            };
            let both = "<CommonPrefixes><Prefix>d/f4/</Prefix></CommonPrefixes><CommonPrefixes><Prefix>d/f5/</Prefix></CommonPrefixes>";
            let listed = format!("<ListBucketResult><Contents><Key>d/f3</Key><Size>7</Size></Contents><Contents><Key>d/f5</Key><Size>8</Size></Contents>{both}{more}</ListBucketResult>");
            ("200 OK".into(), if asked.contains("max-keys=1000") { listed } else { "<ListBucketResult/>".into() }.into_bytes())
        });
        let paths: Vec<String> = (0..40).map(|n| format!("/b/d/f{n}")).collect();
        let found = s3.stat_new(&paths);
        assert_eq!(said.lock().unwrap().len(), 1);
        assert!(found[3].as_ref().is_ok_and(|e| !e.is_dir && e.size == 7) && found[4].as_ref().is_ok_and(|e| e.is_dir));
        assert!(found[5].as_ref().is_ok_and(|e| !e.is_dir && e.size == 8), "the file, as when it is asked about alone");
        assert!(found.iter().enumerate().all(|(n, e)| matches!(n, 3..=5) || *e == Err(RemoteError::NotFound)));
        long.store(true, std::sync::atomic::Ordering::SeqCst);
        said.lock().unwrap().clear();
        s3.stat_new(&paths);
        assert_eq!(std::mem::take(&mut *said.lock().unwrap()).iter().filter(|q| q.contains("max-keys=1000")).count(), 4, "a folder without an end is left");
        s3.stat_many(&paths);
        let said = said.lock().unwrap();
        assert_eq!(said.iter().filter(|q| q.contains("max-keys=1000")).count(), 0, "what may be replaced or deleted is asked about itself");
        assert_eq!(said.iter().filter(|q| q.starts_with("HEAD")).count(), 40);
    }

    #[test]
    fn a_rename_leaves_a_newer_file_where_it_is() {
        let (s3, said) = server(|asked| match asked {
            "HEAD /b/new" => ("404 Not Found".into(), Vec::new()),
            _ if asked.starts_with("HEAD") => ("200 OK\r\nETag: \"1\"".into(), vec![0; 3]),
            _ if asked.starts_with("GET") => ("200 OK".into(), b"<ListBucketResult/>".to_vec()),
            _ if asked.starts_with("PUT") => ("200 OK".into(), b"<CopyObjectResult/>".to_vec()),
            _ if asked.ends_with(" if") => ("412 Precondition Failed".into(), Vec::new()),
            _ => ("204 No Content".into(), Vec::new()),
        });
        assert!(matches!(s3.rename("/b/old", "/b/new", false), Err(RemoteError::Refused(why)) if why.contains("newer")));
        assert_eq!(deletes(&said), ["DELETE /b/old if"]);
    }

    /// A server without conditions: the newer version is seen by one more look.
    #[test]
    fn without_conditions_a_newer_file_still_stays() {
        for newer in [false, true] {
            let looks = std::sync::atomic::AtomicUsize::new(0);
            let (s3, said) = server(move |asked| match asked {
                "HEAD /b/new" => ("404 Not Found".into(), Vec::new()),
                _ if asked.starts_with("HEAD") => {
                    let tag = if newer && looks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0 { 2 } else { 1 };
                    (format!("200 OK\r\nETag: \"{tag}\""), vec![0; 3])
                }
                _ if asked.starts_with("GET") => ("200 OK".into(), b"<ListBucketResult/>".to_vec()),
                _ if asked.ends_with(" new") || asked.ends_with(" if") => ("501 Not Implemented".into(), Vec::new()),
                _ if asked.starts_with("PUT") => ("200 OK".into(), b"<CopyObjectResult/>".to_vec()),
                _ => ("204 No Content".into(), Vec::new()),
            });
            let done = s3.rename("/b/old", "/b/new", false);
            assert_eq!(done.is_ok(), !newer, "{done:?}");
            assert_eq!(deletes(&said).iter().any(|s| s == "DELETE /b/old"), !newer);
        }
    }

    /// The answer to the DELETE is lost, and somebody puts a new file there before the next try.
    #[test]
    fn a_repeated_delete_looks_again() {
        for came in [false, true] {
            let deleted = std::sync::atomic::AtomicBool::new(false);
            let (s3, said) = server(move |asked| match asked {
                "HEAD /b/new" => ("404 Not Found".into(), Vec::new()),
                _ if asked.starts_with("HEAD") => match (deleted.load(std::sync::atomic::Ordering::Relaxed), came) {
                    (false, _) => ("200 OK\r\nETag: \"1\"".into(), vec![0; 3]),
                    (true, true) => ("200 OK\r\nETag: \"2\"".into(), vec![0; 3]),
                    (true, false) => ("404 Not Found".into(), Vec::new()),
                },
                _ if asked.starts_with("GET") => ("200 OK".into(), b"<ListBucketResult/>".to_vec()),
                _ if asked.ends_with(" new") || asked.ends_with(" if") => ("501 Not Implemented".into(), Vec::new()),
                _ if asked.starts_with("PUT") => ("200 OK".into(), b"<CopyObjectResult/>".to_vec()),
                _ => {
                    deleted.store(true, std::sync::atomic::Ordering::Relaxed);
                    ("503 Slow Down".into(), Vec::new())
                }
            });
            assert_eq!(s3.rename("/b/old", "/b/new", false).is_ok(), !came);
            assert_eq!(deletes(&said).iter().filter(|s| *s == "DELETE /b/old").count(), 1);
        }
    }

    /// A file came into it after the look: only the folder's own mark is deleted.
    #[test]
    fn an_empty_folder_is_deleted_without_what_just_came_into_it() {
        let asked_before = std::sync::atomic::AtomicBool::new(false);
        let (s3, said) = server(move |asked| {
            if !asked.starts_with("GET") {
                return ("200 OK".into(), Vec::new());
            }
            let came = if asked_before.swap(true, std::sync::atomic::Ordering::Relaxed) { "<Contents><Key>d/new</Key><Size>1</Size></Contents>" } else { "" };
            ("200 OK".into(), format!("<ListBucketResult><Contents><Key>d/</Key><Size>0</Size></Contents>{came}</ListBucketResult>").into_bytes())
        });
        s3.delete_empty_dir("/b/d").unwrap();
        assert_eq!(deletes(&said), ["DELETE /b/d/"]);
        assert!(s3.delete_empty_dir("/b/d").is_err(), "it is no longer empty");
    }

    /// Stopped while the last part was on its way: the file must not appear on the server.
    #[test]
    fn a_stopped_upload_is_not_put_together() {
        struct Source(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Read for Source {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.load(std::sync::atomic::Ordering::SeqCst) { Err(std::io::Error::other("stopped")) } else { Ok(buf.len()) }
            }
        }
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = std::sync::Arc::clone(&stopped);
        let (s3, said) = server(move |asked| match asked {
            _ if asked.contains("uploads=") => ("200 OK".into(), b"<InitiateMultipartUploadResult><UploadId>u</UploadId></InitiateMultipartUploadResult>".to_vec()),
            _ if asked.starts_with("PUT") => {
                stop.fetch_or(asked.contains("partNumber=3"), std::sync::atomic::Ordering::SeqCst);
                ("200 OK\r\nETag: \"p\"".into(), Vec::new())
            }
            _ => ("200 OK".into(), b"<CompleteMultipartUploadResult/>".to_vec()),
        });
        assert_eq!(s3.write("/b/x", 2 * PART + 1, &mut Source(stopped)), Err(RemoteError::Stopped("stopped".into())));
        let said = said.lock().unwrap();
        assert!(!said.iter().any(|s| s == "POST /b/x?uploadId=u") && said.iter().any(|s| s == "DELETE /b/x?uploadId=u"), "{said:?}");
    }

    #[test]
    fn a_cut_listing_is_never_a_whole_one() {
        assert!(page("<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>", "b", "").is_err());
        assert!(page("<html/>", "b", "").is_err());
    }

    #[test]
    fn only_the_right_answer_confirms_a_copy() {
        assert!(confirmed("<CopyObjectResult><ETag>x</ETag></CopyObjectResult>", "CopyObjectResult").is_ok());
        assert!(matches!(confirmed("<Error><Code>InternalError</Code></Error>", "CopyObjectResult"), Err(RemoteError::Temporary(_))));
        assert!(confirmed("<html/>", "CopyObjectResult").is_err());
    }

    #[test]
    fn errors_say_what_to_do() {
        assert!(matches!(refused(403, "SignatureDoesNotMatch", ""), RemoteError::SignIn(_)));
        assert!(matches!(refused(403, "AccessDenied", "Forbidden: Invalid signature"), RemoteError::SignIn(_)));
        assert!(matches!(refused(403, "AccessDenied", "Forbidden: No such key: GK1"), RemoteError::SignIn(_)));
        assert!(matches!(refused(403, "AccessDenied", "Access Denied"), RemoteError::Refused(_)));
        assert!(matches!(refused(503, "SlowDown", ""), RemoteError::Temporary(_)));
        assert!(matches!(refused(404, "NoSuchKey", ""), RemoteError::NotFound));
    }

    #[test]
    fn the_address_is_only_a_server() {
        let new = |a: &str| S3::new(a, "", "k", "s".to_owned().into(), None, Duration::from_secs(5));
        assert!(new("https://h/bucket").is_err() && new("https://k:s@h").is_err() && new("h:9000").is_err());
        let s3 = new("http://nas:9000").unwrap();
        assert_eq!((s3.host.as_str(), s3.bucket_in_host), ("nas:9000", false));
        for (host, region) in [
            ("s3.eu-central-1.amazonaws.com", "eu-central-1"), ("s3.amazonaws.com", "us-east-1"), ("s3.us-west-004.backblazeb2.com", "us-west-004"),
            ("abc.r2.cloudflarestorage.com", "auto"), ("s3.wasabisys.com", "us-east-1"), ("fra1.digitaloceanspaces.com", "fra1"), ("192.168.1.5", "us-east-1"),
        ] {
            assert_eq!(region_of(host), region, "{host}");
        }
    }
}
