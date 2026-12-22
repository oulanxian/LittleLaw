//! Local desktop policy. Only the UI opens this gate; neither public invitations
//! nor incoming signals can install, load, or expand a grant.
use super::*;
use std::fs;

pub(super) struct Grant {
    peer: String,
    binding: String,
    verifier: [u8; 32],
    input: bool,
    permissions: Permissions,
}

fn binding(engine: &Engine, peer_id: &str) -> Result<String> {
    let peer = engine_store(engine).get_peer(peer_id)?
        .ok_or(Error::Arg("unknown trusted device"))?;
    if peer.token.is_empty() || !remote::is_valid_fingerprint(&peer.cert_fingerprint) {
        return Err(Error::Arg("device is not paired"));
    }
    // A new pairing, even with the same device ID, needs fresh authorization.
    let data = obj(vec![
        ("host", sv(&engine.identity.fingerprint)),
        ("peer", sv(peer_id)),
        ("fingerprint", sv(&peer.cert_fingerprint)),
        ("paired", iv(peer.paired_at_ms)),
        ("token", sv(&peer.token)),
    ]);
    Ok(base64_encode(&llcrypto::sha256(data.to_json().as_bytes())))
}

impl Grant {
    pub(super) fn valid(&self, engine: &Engine, peer_id: &str) -> bool {
        self.peer == peer_id && binding(engine, peer_id).is_ok_and(|b| b == self.binding)
    }

    pub(super) fn scope(&self, capability: Capability) -> (Capability, Permissions, [u8; 32]) {
        let cap = if self.input { capability } else { Capability::ViewOnly };
        (cap, self.permissions, self.verifier)
    }

    fn permissions_json(&self) -> Value {
        permissions_json(self.permissions, if self.input {
            Capability::FullControl
        } else {
            Capability::ViewOnly
        })
    }

    fn save(&self, dir: &Path) -> Result<()> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(dir)?;
        let data = obj(vec![
            ("peerId", sv(&self.peer)),
            ("binding", sv(&self.binding)),
            ("verifier", sv(&base64_encode(&self.verifier))),
            ("permissions", self.permissions_json()),
        ]);
        let encrypted = FileVault::open(dir)?.encrypt_bytes(data.to_json().as_bytes())?;
        crate::identity::atomic_write(&dir.join("grant.v1"), &encrypted)
    }

    fn load(engine: &Engine, dir: &Path) -> Result<Self> {
        let encrypted = fs::read(dir.join("grant.v1"))?;
        let vault = crate::vault_migrate::open_existing_vault(dir)?;
        let data = vault.decrypt_bytes(&encrypted)?;
        let v = json::parse(std::str::from_utf8(&data).map_err(|_| Error::Format("invalid grant"))?)?;
        let peer = req_str(&v, "peerId")?.to_string();
        let binding = binding(engine, &peer)?;
        if binding != req_str(&v, "binding")? {
            return Err(Error::Arg("trusted pairing changed"));
        }
        let verifier = base64_decode(req_str(&v, "verifier")?)?.try_into()
            .map_err(|_| Error::Format("invalid grant verifier"))?;
        let p = v.get("permissions").ok_or_else(arg_err)?;
        Ok(Grant { peer, binding, verifier, input: opt_bool(p, "input"),
            permissions: parse_permissions(Some(p)).1 })
    }
}

pub(super) fn configure(engine: &Engine, v: &Value, now: i64) -> Result<Value> {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return Err(Error::Arg("trusted host requires a desktop"));
    }
    // Deliberately excluded from the identity/database backup allowlist.
    let dir = engine.data_dir.as_ref().ok_or(Error::Arg("trusted host needs dataDir"))?
        .join("remote-access");
    let path = dir.join("grant.v1");
    let mut remote = lock(&engine.remote);
    let mut events = Vec::new();
    match req_str(v, "action")? {
        "load" => {
            remote.trusted = None;
            if path.try_exists()? {
                remote.trusted = Some(Grant::load(engine, &dir)?);
            }
        }
        "set" => {
            if remote.state_str() != "idle" || remote.public_host.session_info().is_some()
                || remote.public_host.pending_request().is_some() {
                return Err(Error::Arg("end the current session before changing trusted access"));
            }
            let peer = req_str(v, "peerId")?.to_string();
            let password = req_str(v, "password")?;
            if password.trim().chars().count() < 12 || password.len() > 256 {
                return Err(Error::Arg("access key must be 12 characters to 256 bytes"));
            }
            let p = v.get("permissions").ok_or_else(arg_err)?;
            if !opt_bool(p, "view") {
                return Err(Error::Arg("explicit screen grant required"));
            }
            let grant = Grant {
                binding: binding(engine, &peer)?,
                peer,
                verifier: remote::unattended_verifier(&engine.identity.fingerprint, password),
                input: opt_bool(p, "input") && remote.platform_capability.allows_input(),
                permissions: parse_permissions(Some(p)).1,
            };
            grant.save(&dir)?;
            remote.trusted = Some(grant);
        }
        "clear" => {
            remote.trusted = None;
            if remote.host.session_info().is_some_and(|s| s.unattended) {
                let out = remote.host.end_session(now);
                if let Some(peer) = remote.host_peer_id.take() {
                    remote.queue_messages(&peer, &out.send);
                }
                for event in &out.events {
                    events.push(host_event_json(engine, &remote, event));
                }
            }
            if let Err(e) = fs::remove_file(path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e.into());
                }
            }
        }
        _ => return Err(arg_err()),
    }
    let mut extra = vec![("enabled", bv(remote.trusted.is_some()))];
    if let Some(grant) = &remote.trusted {
        extra.push(("peerId", sv(&grant.peer)));
        extra.push(("permissions", grant.permissions_json()));
    }
    Ok(remote_outcome(engine, &mut remote, events, extra))
}
