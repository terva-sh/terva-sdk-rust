//! SealedState — how a standalone connector keeps its OWN credentials
//! without handing terva its whole state, and without terva handing it a
//! private key. The Rust port of `terva/packages/agent/connsdk/sealedstate.go`
//! plus the shared-file half of `terva/packages/secrets` (envelope.go, the
//! field encoding), byte-compatible on every artifact the two sides exchange:
//! the key-file format, the `enc:age:v2:` field encoding, and the bound
//! plaintext `{"b":"<scope>|<path>","v":"<value>"}`.
//!
//! The connector holds its own age key, in its own state directory, and
//! seals each declared secret to TWO recipients: its own, and terva's. Both
//! can open exactly the declared values; neither can open the other's key.
//! Everything else in the file — chat ids, pairing claims, poll offsets —
//! stays plaintext, so a connector's state remains as inspectable as it
//! ever was.
//!
//! The dual recipient is not politeness. terva has to be able to open these
//! values to rotate or audit them, and it must be able to do that while the
//! connector is stopped, disabled, or uninstalled — which rules out asking
//! the connector to do it. See terva's `docs/proposals/secrets-at-rest.md`
//! §8.3–8.4.
//!
//! # Bootstrap needs no handshake
//!
//! terva's recipient is a PUBLIC key recorded in its `config.json`, so a
//! connector can read it during its host-less `setup` verb, before it has
//! ever spoken to a host. That is why sealing works on first configuration
//! rather than only after a connection.
//!
//! # How terva learns the recipient
//!
//! From the HANDSHAKE, and only from there. Set [`ServeConfig::secrets`] to
//! this same value and the SDK declares the recipient and the declared
//! paths in hello; the host records them and can then re-seal during a key
//! rotation. The state file is never a source for that: it is writable by
//! anything that can write `$TERVA_HOME`, so trusting a recipient from it
//! would turn write access into future read access.
//!
//! [`ServeConfig::secrets`]: crate::ServeConfig

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;

use age::secrecy::ExposeSecret;
use age::x25519::{Identity, Recipient};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

/// Marks a field-encrypted value: `"enc:age:v2:" + base64(binary age
/// ciphertext)`, whose plaintext is a bound value (`{"b","v"}`). Versioned so
/// a future scheme can coexist during a migration instead of guessing from
/// shape.
pub const FIELD_PREFIX: &str = "enc:age:v2:";

/// The original UNBOUND encoding. The host's migration and rotation can still
/// open one; a point of use (this module) refuses it — an unbound value
/// cannot prove it has not been moved, which is the whole point of v2.
pub const LEGACY_FIELD_PREFIX: &str = "enc:age:v1:";

/// Reports whether `s` carries EITHER field encoding — the "is this still
/// plaintext?" test. Opening a value goes through the bound decode, which
/// accepts only v2.
pub fn is_encrypted_field(s: &str) -> bool {
    s.starts_with(FIELD_PREFIX) || s.starts_with(LEGACY_FIELD_PREFIX)
}

/// A standalone connector's sealed state: its config file, its own key, and
/// the declared JSON Pointers that hold secret values.
///
/// `paths` is what lets the file be called clean rather than merely
/// unscanned: scanning for the encryption marker proves what IS sealed,
/// never what SHOULD have been — and since host `246f23d3` the agent's read
/// access to `connectors/<name>/` is earned by exactly this declaration
/// being registered and satisfied.
#[derive(Debug, Clone)]
pub struct SealedState {
    /// The connector's registered name; it decides the state directory and
    /// the binding scope (`conn:<name>`).
    pub name: String,
    /// JSON Pointers to the secret values in this connector's config, e.g.
    /// `"/access_token"`.
    pub paths: Vec<String>,
    /// An explicit terva home, `None` for the process environment
    /// ([`terva_env::terva_home`]). Everything derives from it: the state
    /// dir (`<home>/connectors/<name>`) and where terva's recipient is read
    /// (`<home>/config.json`).
    home: Option<PathBuf>,
}

impl SealedState {
    pub fn new(
        name: impl Into<String>,
        paths: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            name: name.into(),
            paths: paths.into_iter().map(Into::into).collect(),
            home: None,
        }
    }

    /// Like [`SealedState::new`] but rooted at an explicit terva home
    /// instead of the process environment — for hermetic tests and
    /// embedders that already resolved the home themselves. One knob, not
    /// two: the state dir and the recipient lookup must never disagree
    /// about which home they mean.
    pub fn with_home(
        home: impl Into<PathBuf>,
        name: impl Into<String>,
        paths: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            home: Some(home.into()),
            ..Self::new(name, paths)
        }
    }

    fn home(&self) -> PathBuf {
        self.home.clone().unwrap_or_else(terva_env::terva_home)
    }

    /// The connector's state directory.
    pub fn dir(&self) -> PathBuf {
        self.home().join("connectors").join(&self.name)
    }

    /// The connector's config file.
    pub fn path(&self) -> PathBuf {
        self.dir().join("config.json")
    }

    /// The connector's own key. Separate from terva's: a compromised
    /// connector must not be able to open the host's files, which is exactly
    /// what sharing terva's key would have allowed.
    pub fn key_path(&self) -> PathBuf {
        self.dir().join("secrets.key")
    }

    fn scope(&self) -> String {
        format!("conn:{}", self.name)
    }

    /// Reads the config and opens every declared secret with the connector's
    /// own key, returning the document with plaintext back in place.
    /// Deserialize it into whatever shape the connector uses.
    ///
    /// An absent file is an empty document, not an error: a connector that
    /// has never been configured is a normal state. With no key of our own
    /// yet, nothing we wrote is sealed, so the raw bytes pass through.
    pub fn load(&self) -> io::Result<Vec<u8>> {
        let bytes = match fs::read(self.path()) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(b"{}".to_vec()),
            Err(e) => return Err(e),
        };
        let Some(id) = self.identity(false)? else {
            return Ok(bytes);
        };
        open_doc(&bytes, &self.scope(), &self.paths, &id)
    }

    /// [`SealedState::load`] straight into the connector's own config type —
    /// the shape nearly every connector wants, since the bytes exist only to
    /// be deserialized. Rust-side ergonomics; the Go SDK's `Load` has no
    /// twin for it, and nothing about the file changes.
    ///
    /// A connector that has never been configured loads from `{}`, so give
    /// the type `#[serde(default)]` if that should deserialize rather than
    /// fail on a missing field. It is the state worth handling well: it is
    /// every connector's first run.
    ///
    /// The error names a position but never carries `serde_json`'s message.
    /// By this point the document holds OPENED secrets, and serde's type
    /// errors quote the offending value (`invalid type: string "syt_…"`) —
    /// a config schema change must not turn the connector's own error log
    /// into the leak that the sealing was for.
    pub fn load_as<T: DeserializeOwned>(&self) -> io::Result<T> {
        let bytes = self.load()?;
        serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::other(format!(
                "parse {}: unexpected config shape at line {} column {}",
                self.path().display(),
                e.line(),
                e.column()
            ))
        })
    }

    /// Seals every declared secret and writes the config, owner-only
    /// (0700 dir, 0600 file, tmp + rename).
    ///
    /// Sealing is best-effort in exactly one direction: with no terva
    /// recipient available the file is written PLAINTEXT, as it always was,
    /// because a connector must remain configurable on a host that has never
    /// run `terva secret init`. Any other failure fails the write rather
    /// than silently downgrading it.
    pub fn save(&self, doc: &[u8]) -> io::Result<()> {
        let Some(terva) = self.host_recipient()? else {
            return terva_env::write_private(&self.path(), &normalize(doc));
        };
        let id = self
            .identity(true)?
            .expect("identity(create=true) mints a key or errors");
        let own = id.to_public();
        let sealed = seal_doc(
            doc,
            &self.scope(),
            &self.paths,
            &[&own as &dyn age::Recipient, &terva as &dyn age::Recipient],
        )?;
        terva_env::write_private(&self.path(), &sealed)
    }

    /// [`SealedState::load_as`]'s other half: serialize and save in one step.
    ///
    /// Two things worth knowing, both about what the file IS:
    ///
    /// The value must serialize to a JSON **object**, refused here rather
    /// than left to the sealing layer. [`SealedState::save`] inherits an
    /// asymmetry from the Go SDK — the plaintext path normalizes whatever it
    /// is given, the sealing path insists on an object — so an array would
    /// write happily on a host that never ran `terva secret init` and fail
    /// on one that did. Discovering a constraint at the moment encryption
    /// gets turned on is the worst available time.
    ///
    /// The whole document is replaced, so the type has to model everything
    /// in the file. A field this type does not carry is a field the next
    /// save drops: undeclared plaintext values — chat ids, poll offsets,
    /// pairing claims — are state, not spare room. `#[serde(flatten)]` into
    /// a catch-all map is the escape hatch when a connector genuinely does
    /// not know the whole shape.
    pub fn save_as<T: Serialize + ?Sized>(&self, value: &T) -> io::Result<()> {
        let doc = serde_json::to_value(value).map_err(|_| {
            io::Error::other(format!(
                "serialize {}: the config could not be encoded as JSON",
                self.path().display()
            ))
        })?;
        let Value::Object(root) = doc else {
            return Err(io::Error::other(format!(
                "serialize {}: a connector's state file must be a JSON object, not {}",
                self.path().display(),
                type_name(&doc)
            )));
        };
        self.save(&encode_doc(&root)?)
    }

    /// Reports whether every declared secret in the file on disk is sealed,
    /// naming the first that is not. An absent file is clean — there is
    /// nothing in it to leak.
    pub fn clean(&self) -> io::Result<()> {
        let bytes = match fs::read(self.path()) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        clean_doc(&bytes, &self.paths)
    }

    /// This connector's PUBLIC key, or `None` when it has no key yet
    /// (nothing has been sealed). Never creates one: minting a key as a side
    /// effect of being asked for its public half would register a component
    /// that holds no secrets.
    pub fn recipient(&self) -> io::Result<Option<String>> {
        Ok(self.identity(false)?.map(|id| id.to_public().to_string()))
    }

    /// Loads the connector's own key, minting one when `create` is set.
    /// Never memoized: a cached identity outlives a rotation, and the
    /// connector's key can rotate independently of terva's.
    fn identity(&self, create: bool) -> io::Result<Option<Identity>> {
        match fs::read_to_string(self.key_path()) {
            Ok(content) => parse_identity(&content).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                let id = Identity::generate();
                let mut content = String::new();
                let _ = writeln!(
                    content,
                    "# {} connector key — opens this connector's own secrets",
                    self.name
                );
                let _ = writeln!(content, "# public key: {}", id.to_public());
                let _ = writeln!(content, "{}", id.to_string().expose_secret());
                terva_env::write_private(&self.key_path(), content.as_bytes())?;
                Ok(Some(id))
            }
            Err(e) => Err(e),
        }
    }

    /// Reads terva's PUBLIC recipient out of its `config.json`.
    ///
    /// Deliberately a hand-rolled read of one field: the contract a
    /// connector depends on has to be "a public key at a known path in a
    /// JSON file", not "link terva's config package". `None` means the host
    /// has no at-rest encryption configured — the plaintext-degradation
    /// path, never an error.
    fn host_recipient(&self) -> io::Result<Option<Recipient>> {
        let path = self.home().join("config.json");
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let cfg: Value = serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::other(format!("read terva recipient: {e}")))?;
        let recipient = cfg
            .get("secrets")
            .and_then(|s| s.get("recipient"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if recipient.is_empty() {
            return Ok(None);
        }
        recipient
            .trim()
            .parse::<Recipient>()
            .map(Some)
            .map_err(|e| io::Error::other(format!("parse terva recipient: {e}")))
    }
}

/// Reads an identity out of key-file content in the age-keygen format: any
/// number of blank or `#`-comment lines around a single `AGE-SECRET-KEY-1…`
/// line. Trailing material after the first key line is rejected rather than
/// ignored — two keys in one file is a confused state, not a choice.
fn parse_identity(content: &str) -> io::Result<Identity> {
    let mut found: Option<Identity> = None;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if found.is_some() {
            return Err(io::Error::other(
                "secrets key holds more than one non-comment line",
            ));
        }
        let id = line
            .parse::<Identity>()
            .map_err(|e| io::Error::other(format!("parse secrets key: {e}")))?;
        found = Some(id);
    }
    found.ok_or_else(|| io::Error::other("secrets key holds no AGE-SECRET-KEY line"))
}

/// Names the one location a sealed value belongs to: `<scope>|<location>`.
fn binding(scope: &str, location: &str) -> String {
    format!("{scope}|{location}")
}

/// Seals `value` into the single-line field encoding, BOUND to the location
/// it is being stored at and readable by any of the given recipients. The
/// sealed plaintext is the compact JSON `{"b":binding,"v":value}` — the AAD
/// trick done by hand, because a value that seals only itself can be MOVED
/// to a path whose consumer hands it somewhere visible.
fn encode_field(
    binding: &str,
    value: &str,
    recipients: &[&dyn age::Recipient],
) -> io::Result<String> {
    if binding.is_empty() {
        return Err(io::Error::other(
            "encode field: refusing to seal a value with no binding",
        ));
    }
    let mut plain = Vec::new();
    let bound = serde_json::json!({"b": binding, "v": value});
    serde_json::to_writer(&mut plain, &bound).map_err(io::Error::other)?;
    let ct = encrypt(&plain, recipients)?;
    Ok(format!("{FIELD_PREFIX}{}", BASE64.encode(ct)))
}

/// Opens a field-encoded value and verifies it was sealed FOR the location
/// it was found at. Strict on both counts: an unbound v1 value is refused
/// (it cannot prove it has not been moved) and a binding mismatch is refused
/// (it has been).
fn decode_field(id: &Identity, binding: &str, s: &str) -> io::Result<String> {
    if s.starts_with(LEGACY_FIELD_PREFIX) {
        return Err(io::Error::other(format!(
            "value uses the unbound {LEGACY_FIELD_PREFIX:?} encoding and cannot prove it belongs at {binding:?}; re-seal it with `terva secret migrate`"
        )));
    }
    let Some(b64) = s.strip_prefix(FIELD_PREFIX) else {
        return Err(io::Error::other(format!(
            "not a {FIELD_PREFIX:?}-encoded value"
        )));
    };
    let ct = BASE64
        .decode(b64)
        .map_err(|e| io::Error::other(format!("decode encrypted field: {e}")))?;
    let plain = decrypt(id, &ct)?;
    let bound: Value = serde_json::from_slice(&plain)
        .map_err(|e| io::Error::other(format!("encrypted value is not a bound value: {e}")))?;
    let got = bound.get("b").and_then(Value::as_str).unwrap_or("");
    let value = bound.get("v").and_then(Value::as_str).unwrap_or("");
    if got.is_empty() {
        return Err(io::Error::other("encrypted value carries an empty binding"));
    }
    if got != binding {
        return Err(io::Error::other(format!(
            "encrypted value is bound to {got:?} but was found at {binding:?} — it has been moved, and opening it here would hand it to the wrong consumer"
        )));
    }
    Ok(value.to_string())
}

/// Seals plaintext in the binary age format, readable by ANY of the given
/// recipients — several recipients is what makes rotation safe to interrupt.
fn encrypt(plain: &[u8], recipients: &[&dyn age::Recipient]) -> io::Result<Vec<u8>> {
    if recipients.is_empty() {
        return Err(io::Error::other("encrypt: no recipients"));
    }
    let encryptor = age::Encryptor::with_recipients(recipients.iter().copied())
        .map_err(|e| io::Error::other(format!("age encrypt: {e}")))?;
    let mut buf = Vec::new();
    let mut w = encryptor
        .wrap_output(&mut buf)
        .map_err(|e| io::Error::other(format!("age encrypt: {e}")))?;
    w.write_all(plain)?;
    w.finish()?;
    Ok(buf)
}

/// Opens an age stream with `id`.
fn decrypt(id: &Identity, ct: &[u8]) -> io::Result<Vec<u8>> {
    age::decrypt(id, ct).map_err(|e| io::Error::other(format!("age decrypt: {e}")))
}

// ---------------------------------------------------------------------------
// The shared-file envelope (per-value, path-bound, declared paths only)
// ---------------------------------------------------------------------------

/// Encrypts every declared path that is still plaintext, to all of
/// `recipients`. A value already sealed is left exactly as it is: re-sealing
/// on every write would churn the file and, worse, would quietly re-bind a
/// value that had been MOVED there. An absent path is not an error — a
/// connector that has not been configured yet has no token.
fn seal_doc(
    doc: &[u8],
    scope: &str,
    paths: &[String],
    recipients: &[&dyn age::Recipient],
) -> io::Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(err_undeclared());
    }
    if recipients.is_empty() {
        return Err(io::Error::other("secrets: seal with no recipients"));
    }
    let mut root = decode_doc(doc)?;
    for p in paths {
        let Some(cur) = pointer_get(&Value::Object(root.clone()), p)? else {
            continue; // not configured yet
        };
        let s = match cur {
            Value::String(s) => s,
            other => {
                return Err(io::Error::other(format!(
                    "secrets: {p} holds a {}, and only a JSON string can be sealed",
                    type_name(&other)
                )))
            }
        };
        if s.is_empty() || is_encrypted_field(&s) {
            continue;
        }
        let sealed = encode_field(&binding(scope, p), &s, recipients)?;
        pointer_set(&mut root, p, sealed)?;
    }
    encode_doc(&root)
}

/// Decrypts every declared path, returning a document with the plaintext
/// back in place. A value that is not sealed passes through: a file written
/// before the component learned to seal is still usable, and the next seal
/// fixes it.
fn open_doc(doc: &[u8], scope: &str, paths: &[String], id: &Identity) -> io::Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(err_undeclared());
    }
    let mut root = decode_doc(doc)?;
    for p in paths {
        let Some(cur) = pointer_get(&Value::Object(root.clone()), p)? else {
            continue;
        };
        let Value::String(s) = cur else { continue };
        if !is_encrypted_field(&s) {
            continue;
        }
        let plain = decode_field(id, &binding(scope, p), &s)
            .map_err(|e| io::Error::other(format!("{p}: {e}")))?;
        pointer_set(&mut root, p, plain)?;
    }
    encode_doc(&root)
}

/// Reports whether every declared path in `doc` is sealed, naming the first
/// that is not. This is what the host's per-read gate is built on, and the
/// reason declared paths exist at all.
fn clean_doc(doc: &[u8], paths: &[String]) -> io::Result<()> {
    if paths.is_empty() {
        return Err(err_undeclared());
    }
    let root = decode_doc(doc)?;
    let root = Value::Object(root);
    for p in paths {
        let Some(cur) = pointer_get(&root, p)? else {
            continue;
        };
        let s = match cur {
            Value::String(s) => s,
            other => {
                return Err(io::Error::other(format!(
                    "{p} holds a {}, which no declaration can vouch for",
                    type_name(&other)
                )))
            }
        };
        if s.is_empty() {
            continue;
        }
        if !is_encrypted_field(&s) {
            return Err(io::Error::other(format!("{p} is plaintext")));
        }
    }
    Ok(())
}

fn err_undeclared() -> io::Error {
    io::Error::other("secrets: no declared secret paths for this file")
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Parses a document. An empty or all-whitespace document is an empty
/// object; anything else must BE an object. Integers survive exactly
/// (serde_json keeps i64/u64 out of float space, the trap Go's default
/// decoder needed `UseNumber` to avoid).
fn decode_doc(doc: &[u8]) -> io::Result<Map<String, Value>> {
    if doc.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Map::new());
    }
    let v: Value = serde_json::from_slice(doc).map_err(|e| {
        io::Error::other(format!(
            "secrets: envelope document is not a JSON object: {e}"
        ))
    })?;
    match v {
        Value::Object(m) => Ok(m),
        Value::Null => Ok(Map::new()),
        _ => Err(io::Error::other(
            "secrets: envelope document is not a JSON object",
        )),
    }
}

/// Two-space-indented with a trailing newline — the same on-disk shape the
/// host writes, so turning encryption on does not show up as a whole-file
/// reformat.
fn encode_doc(root: &Map<String, Value>) -> io::Result<Vec<u8>> {
    let mut b =
        serde_json::to_vec_pretty(&Value::Object(root.clone())).map_err(io::Error::other)?;
    b.push(b'\n');
    Ok(b)
}

/// Re-marshals a document so an unsealed write looks like a sealed one.
/// A document that does not parse passes through untouched — the write
/// itself is the caller's statement, not ours to veto.
fn normalize(doc: &[u8]) -> Vec<u8> {
    match serde_json::from_slice::<Value>(doc) {
        Ok(v) => {
            let mut b = serde_json::to_vec_pretty(&v).unwrap_or_else(|_| doc.to_vec());
            b.push(b'\n');
            b
        }
        Err(_) => doc.to_vec(),
    }
}

/// Resolves an RFC 6901 pointer. `None` distinguishes "absent" from
/// "present and empty", which matters: absent is a component that has not
/// been configured, and that is not a problem to report.
fn pointer_get(root: &Value, pointer: &str) -> io::Result<Option<Value>> {
    let tokens = pointer_tokens(pointer)?;
    let mut cur = root;
    for tok in &tokens {
        match cur {
            Value::Object(m) => match m.get(tok) {
                Some(v) => cur = v,
                None => return Ok(None),
            },
            Value::Array(a) => match tok.parse::<usize>().ok().and_then(|i| a.get(i)) {
                Some(v) => cur = v,
                None => return Ok(None),
            },
            _ => return Ok(None),
        }
    }
    Ok(Some(cur.clone()))
}

/// Writes through a pointer whose parents already exist — seal and open
/// only ever rewrite a value they just read.
fn pointer_set(root: &mut Map<String, Value>, pointer: &str, value: String) -> io::Result<()> {
    let tokens = pointer_tokens(pointer)?;
    let unresolved = || io::Error::other(format!("secrets: {pointer} does not resolve"));
    let mut cur: &mut Value = {
        // The first token addresses the root map directly.
        let (first, rest) = tokens.split_first().expect("pointer_tokens is non-empty");
        let mut v = root.get_mut(first.as_str()).ok_or_else(unresolved)?;
        for tok in rest.iter().take(rest.len().saturating_sub(1)) {
            v = match v {
                Value::Object(m) => m.get_mut(tok.as_str()).ok_or_else(unresolved)?,
                Value::Array(a) => {
                    let i = tok.parse::<usize>().map_err(|_| unresolved())?;
                    a.get_mut(i).ok_or_else(unresolved)?
                }
                _ => return Err(unresolved()),
            };
        }
        if rest.is_empty() {
            *v = Value::String(value);
            return Ok(());
        }
        v
    };
    let last = tokens.last().expect("pointer_tokens is non-empty");
    match &mut cur {
        Value::Object(m) => {
            m.insert(last.clone(), Value::String(value));
            Ok(())
        }
        Value::Array(a) => {
            let i = last.parse::<usize>().map_err(|_| unresolved())?;
            let slot = a.get_mut(i).ok_or_else(unresolved)?;
            *slot = Value::String(value);
            Ok(())
        }
        _ => Err(unresolved()),
    }
}

/// Splits and unescapes a JSON Pointer. `~1` is `/` and `~0` is `~`, and the
/// order matters: unescaping `~0` first would turn `~01` into `~1` and then
/// into `/`.
fn pointer_tokens(pointer: &str) -> io::Result<Vec<String>> {
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(io::Error::other(format!(
            "secrets: {pointer:?} is not a JSON Pointer (it must start with /)"
        )));
    };
    Ok(rest
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // TERVA_HOME is process-global; every test that touches it holds this.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn recipients(ids: &[&Identity]) -> Vec<Recipient> {
        ids.iter().map(|id| id.to_public()).collect()
    }

    fn as_dyn(rs: &[Recipient]) -> Vec<&dyn age::Recipient> {
        rs.iter().map(|r| r as &dyn age::Recipient).collect()
    }

    #[test]
    fn field_round_trip_and_binding_refusal() {
        let id = Identity::generate();
        let rs = recipients(&[&id]);
        let sealed = encode_field("conn:matrix|/access_token", "syt_secret", &as_dyn(&rs)).unwrap();
        assert!(sealed.starts_with(FIELD_PREFIX));
        assert!(!sealed.contains('\n'), "field encoding must be single-line");
        let plain = decode_field(&id, "conn:matrix|/access_token", &sealed).unwrap();
        assert_eq!(plain, "syt_secret");

        // Moved: same ciphertext, different location — refused, naming both.
        let err = decode_field(&id, "conn:matrix|/other", &sealed).unwrap_err();
        assert!(err.to_string().contains("has been moved"), "{err}");

        // v1 refused at a point of use.
        let err = decode_field(&id, "conn:matrix|/access_token", "enc:age:v1:AAAA").unwrap_err();
        assert!(err.to_string().contains("unbound"), "{err}");
    }

    #[test]
    fn dual_recipient_opens_with_either_key() {
        let own = Identity::generate();
        let terva = Identity::generate();
        let rs = recipients(&[&own, &terva]);
        let sealed = encode_field("conn:matrix|/access_token", "tok", &as_dyn(&rs)).unwrap();
        assert_eq!(
            decode_field(&own, "conn:matrix|/access_token", &sealed).unwrap(),
            "tok"
        );
        assert_eq!(
            decode_field(&terva, "conn:matrix|/access_token", &sealed).unwrap(),
            "tok"
        );
    }

    #[test]
    fn seal_skips_absent_empty_and_already_sealed_and_rejects_non_strings() {
        let id = Identity::generate();
        let rs = recipients(&[&id]);
        let paths = vec![
            "/token".to_string(),
            "/nested/key".to_string(),
            "/missing".to_string(),
        ];
        let doc = br#"{"token":"live","nested":{"key":""},"public":"stays"}"#;
        let sealed = seal_doc(doc, "conn:t", &paths, &as_dyn(&rs)).unwrap();
        let v: Value = serde_json::from_slice(&sealed).unwrap();
        let tok = v["token"].as_str().unwrap().to_string();
        assert!(tok.starts_with(FIELD_PREFIX));
        assert_eq!(v["nested"]["key"], "", "empty values stay empty");
        assert_eq!(v["public"], "stays");

        // Idempotent: a second seal leaves the ciphertext byte-identical.
        let resealed = seal_doc(&sealed, "conn:t", &paths, &as_dyn(&rs)).unwrap();
        let v2: Value = serde_json::from_slice(&resealed).unwrap();
        assert_eq!(v2["token"].as_str().unwrap(), tok, "re-seal must not churn");

        // A declared path holding a non-string is a hard error.
        let bad = br#"{"token":42}"#;
        let err = seal_doc(bad, "conn:t", &paths, &as_dyn(&rs)).unwrap_err();
        assert!(err.to_string().contains("only a JSON string"), "{err}");

        // No declaration is unknown, not clean — and not sealable.
        let err = seal_doc(doc, "conn:t", &[], &as_dyn(&rs)).unwrap_err();
        assert!(
            err.to_string().contains("no declared secret paths"),
            "{err}"
        );
    }

    #[test]
    fn open_restores_plaintext_and_passes_unsealed_through() {
        let id = Identity::generate();
        let rs = recipients(&[&id]);
        let paths = vec!["/token".to_string(), "/legacy".to_string()];
        let doc = br#"{"token":"live","legacy":"was-never-sealed","n":9007199254740993}"#;
        let sealed = seal_doc(doc, "conn:t", &paths, &as_dyn(&rs)).unwrap();
        let opened = open_doc(&sealed, "conn:t", &paths, &id).unwrap();
        let v: Value = serde_json::from_slice(&opened).unwrap();
        assert_eq!(v["token"], "live");
        assert_eq!(v["legacy"], "was-never-sealed");
        assert_eq!(
            v["n"].as_i64(),
            Some(9007199254740993),
            "large integers must survive the round trip exactly"
        );
    }

    #[test]
    fn clean_names_the_first_plaintext_path() {
        let id = Identity::generate();
        let rs = recipients(&[&id]);
        let paths = vec!["/a".to_string(), "/b".to_string()];
        let doc = br#"{"a":"live","b":"live"}"#;
        assert!(clean_doc(doc, &paths)
            .unwrap_err()
            .to_string()
            .contains("/a is plaintext"));
        let sealed = seal_doc(doc, "conn:t", &paths, &as_dyn(&rs)).unwrap();
        clean_doc(&sealed, &paths).unwrap();
        // Absent and empty are clean; undeclared is not.
        clean_doc(br#"{}"#, &paths).unwrap();
        assert!(clean_doc(doc, &[]).is_err());
    }

    #[test]
    fn pointer_escaping_and_arrays() {
        let id = Identity::generate();
        let rs = recipients(&[&id]);
        // "~1" → "/", "~0" → "~": the key is literally "a/b~c".
        let paths = vec!["/a~1b~0c".to_string(), "/list/1".to_string()];
        let doc = br#"{"a/b~c":"x","list":["keep","seal-me"]}"#;
        let sealed = seal_doc(doc, "conn:t", &paths, &as_dyn(&rs)).unwrap();
        let v: Value = serde_json::from_slice(&sealed).unwrap();
        assert!(v["a/b~c"].as_str().unwrap().starts_with(FIELD_PREFIX));
        assert_eq!(v["list"][0], "keep");
        assert!(v["list"][1].as_str().unwrap().starts_with(FIELD_PREFIX));
        let opened = open_doc(&sealed, "conn:t", &paths, &id).unwrap();
        let v: Value = serde_json::from_slice(&opened).unwrap();
        assert_eq!(v["a/b~c"], "x");
        assert_eq!(v["list"][1], "seal-me");
    }

    #[test]
    fn key_file_format_matches_age_keygen() {
        let id = Identity::generate();
        let content = format!(
            "# comment\n\n# public key: {}\n{}\n",
            id.to_public(),
            id.to_string().expose_secret()
        );
        let parsed = parse_identity(&content).unwrap();
        assert_eq!(parsed.to_public().to_string(), id.to_public().to_string());

        let two = format!(
            "{}\n{}\n",
            id.to_string().expose_secret(),
            Identity::generate().to_string().expose_secret()
        );
        let err = parse_identity(&two).map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("more than one"));
        let err = parse_identity("# only comments\n").map(|_| ()).unwrap_err();
        assert!(err.to_string().contains("no AGE-SECRET-KEY"));
    }

    /// The full state lifecycle against a scratch TERVA_HOME: plaintext
    /// degradation without a host recipient, sealing once one exists, key
    /// minting on first sealed save, dual-recipient proof (terva's identity
    /// opens the declared value), and load() restoring plaintext.
    #[test]
    fn sealed_state_lifecycle() {
        let _guard = ENV_LOCK.lock().unwrap();
        let home =
            std::env::temp_dir().join(format!("terva-connsdk-sealed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        std::env::set_var("TERVA_HOME", &home);

        let state = SealedState::new("matrix", ["/access_token"]);
        // Never configured: an empty document, and no key minted by reads.
        assert_eq!(state.load().unwrap(), b"{}");
        assert_eq!(state.recipient().unwrap(), None);

        // No host recipient: plaintext, normalized, no key minted.
        let doc = br#"{"access_token":"syt_live","homeserver":"https://m.ex"}"#;
        state.save(doc).unwrap();
        assert_eq!(
            state.recipient().unwrap(),
            None,
            "plaintext save must not mint a key"
        );
        let on_disk = fs::read_to_string(state.path()).unwrap();
        assert!(on_disk.contains("syt_live"), "no recipient -> plaintext");
        assert!(on_disk.ends_with('\n'));
        state.clean().unwrap_err(); // plaintext secret on disk is not clean
        assert_eq!(
            serde_json::from_slice::<Value>(&state.load().unwrap()).unwrap()["access_token"],
            "syt_live"
        );

        // Host turns encryption on: recipient lands in config.json.
        let terva_id = Identity::generate();
        fs::write(
            home.join("config.json"),
            format!(
                r#"{{"secrets":{{"recipient":"{}"}}}}"#,
                terva_id.to_public()
            ),
        )
        .unwrap();

        // Next save converts: value sealed, key minted, file 0600.
        state.save(&state.load().unwrap()).unwrap();
        let on_disk = fs::read_to_string(state.path()).unwrap();
        assert!(
            !on_disk.contains("syt_live"),
            "sealed save must not leak plaintext"
        );
        let v: Value = serde_json::from_str(&on_disk).unwrap();
        let sealed = v["access_token"].as_str().unwrap();
        assert!(sealed.starts_with(FIELD_PREFIX));
        assert_eq!(
            v["homeserver"], "https://m.ex",
            "undeclared values stay plaintext"
        );
        state.clean().unwrap();
        let own_recipient = state
            .recipient()
            .unwrap()
            .expect("key minted on sealed save");
        assert!(own_recipient.starts_with("age1"));

        // Both parties can open the declared value; load() restores it.
        assert_eq!(
            decode_field(&terva_id, "conn:matrix|/access_token", sealed).unwrap(),
            "syt_live",
            "terva's key must open the declared value (dual recipient)"
        );
        let opened: Value = serde_json::from_slice(&state.load().unwrap()).unwrap();
        assert_eq!(opened["access_token"], "syt_live");

        std::env::remove_var("TERVA_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    fn scratch_home(tag: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("terva-connsdk-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        home
    }

    #[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(default)]
    struct DemoConfig {
        homeserver: String,
        access_token: String,
        poll_offset: i64,
    }

    /// The typed pair on an explicit home (no TERVA_HOME, so no env lock):
    /// the empty first run, a round trip with the declared path sealed in
    /// place, and large integers still surviving through serde rather than
    /// only through `Value`.
    #[test]
    fn typed_load_and_save_round_trip() {
        let home = scratch_home("typed");
        let state = SealedState::with_home(&home, "matrix", ["/access_token"]);

        // Never configured: `{}`, which #[serde(default)] absorbs.
        assert_eq!(
            state.load_as::<DemoConfig>().unwrap(),
            DemoConfig::default()
        );

        let terva_id = Identity::generate();
        fs::write(
            home.join("config.json"),
            format!(
                r#"{{"secrets":{{"recipient":"{}"}}}}"#,
                terva_id.to_public()
            ),
        )
        .unwrap();

        let cfg = DemoConfig {
            homeserver: "https://m.ex".into(),
            access_token: "syt_live".into(),
            poll_offset: 9007199254740993,
        };
        state.save_as(&cfg).unwrap();

        let on_disk = fs::read_to_string(state.path()).unwrap();
        assert!(
            !on_disk.contains("syt_live"),
            "save_as must seal the declared path, not just write through"
        );
        assert!(
            on_disk.contains("https://m.ex"),
            "undeclared stays readable"
        );
        state.clean().unwrap();
        assert_eq!(state.load_as::<DemoConfig>().unwrap(), cfg);

        let _ = fs::remove_dir_all(&home);
    }

    /// A parse failure must not quote what it choked on: by load_as the
    /// document holds OPENED secrets, and serde's own message would put the
    /// token in whatever the connector logs.
    #[test]
    fn a_typed_parse_error_never_quotes_the_opened_secret() {
        let home = scratch_home("typed-err");
        let state = SealedState::with_home(&home, "matrix", ["/access_token"]);
        let terva_id = Identity::generate();
        fs::write(
            home.join("config.json"),
            format!(
                r#"{{"secrets":{{"recipient":"{}"}}}}"#,
                terva_id.to_public()
            ),
        )
        .unwrap();
        state
            .save_as(&DemoConfig {
                access_token: "syt_live".into(),
                ..DemoConfig::default()
            })
            .unwrap();

        // The schema moved on: the token's field now wants a number.
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code)]
        struct Reshaped {
            access_token: i64,
        }
        let err = state.load_as::<Reshaped>().unwrap_err().to_string();
        assert!(
            err.contains("line"),
            "the error should locate itself: {err}"
        );
        assert!(
            !err.contains("syt_live"),
            "the parse error must not carry the opened secret: {err}"
        );

        let _ = fs::remove_dir_all(&home);
    }

    /// The object-shape refusal is the same with and without a host
    /// recipient. save()'s plaintext path normalizes anything, so without
    /// this check a non-object would write fine until the day someone ran
    /// `terva secret init`.
    #[test]
    fn save_as_refuses_a_non_object_whether_or_not_sealing_is_on() {
        let sealing = scratch_home("typed-shape-sealed");
        let terva_id = Identity::generate();
        fs::write(
            sealing.join("config.json"),
            format!(
                r#"{{"secrets":{{"recipient":"{}"}}}}"#,
                terva_id.to_public()
            ),
        )
        .unwrap();
        let plain = scratch_home("typed-shape-plain");

        for home in [&sealing, &plain] {
            let state = SealedState::with_home(home, "matrix", ["/access_token"]);
            let err = state.save_as(&vec!["a"]).unwrap_err().to_string();
            assert!(
                err.contains("must be a JSON object, not array"),
                "{home:?}: {err}"
            );
            assert!(
                !state.path().exists(),
                "{home:?}: a refused save must not touch the file"
            );
        }

        let _ = fs::remove_dir_all(&sealing);
        let _ = fs::remove_dir_all(&plain);
    }
}
