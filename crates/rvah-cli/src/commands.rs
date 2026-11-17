use std::path::{Path, PathBuf};
use std::sync::Arc;

use ed25519_dalek::{SigningKey, VerifyingKey};
use rvah_addon_host::{
    keygen, package_dir, read_package_file, sign_package, AddonManager, Capability,
    InProcessRuntime, InstallDecision, Manifest,
};
use rvah_addon_sdk::{AddonProvider, PageItem, ResolveResult};
use rvah_auth::{EncryptedFileVault, Redactor, SecretVault};
use rvah_core::AppCore;
use rvah_data::Database;
use rvah_player::{validate_source, PlayerEvent};
use rvah_testkit::{CatalogEchoProvider, MockPlayer, NoopHost};

const USAGE: &str = "\
rvah — RVAH developer CLI and simulator (mock UI)

USAGE:
  rvah validate <manifest.toml>
  rvah keygen -o <keydir>
  rvah package <addon-dir> -o <pkg.rvah> --key <signing.key>
  rvah sign <pkg.rvah> --key <signing.key>
  rvah install <pkg.rvah> --pubkey <verify.pub> --data-dir <DIR> [--approve]
  rvah addons --data-dir <DIR>
  rvah enable|disable <id> --data-dir <DIR>
  rvah uninstall <id> [--purge] --data-dir <DIR>
  rvah browse <id> [path] --data-dir <DIR>
  rvah resolve <id> <item-id> --data-dir <DIR>
  rvah play <id> <item-id> --data-dir <DIR>
  rvah diagnostics --data-dir <DIR>
  rvah secret-set <id> <name> --data-dir <DIR>   (value read from stdin)
  rvah profile-keygen -o <profile.key>
  rvah profile-export -o <profile.rvah-profile> --key <profile.key> --data-dir <DIR>
  rvah profile-import <profile.rvah-profile> --key <profile.key> --data-dir <DIR>
  rvah profile-restore <profile.rvah-profile> --key <profile.key> --index <url-or-path> --pubkey <verify.pub> --data-dir <DIR> [--channel stable] [--approve]
  rvah repo-index <packages-dir> -o <index.json> --key <signing.key> [--base-url URL] [--channel <id>=<channel>]
  rvah repo-check --index <url-or-path> --pubkey <verify.pub> --data-dir <DIR> [--channel stable]
  rvah repo-install <addon-id> --index <url-or-path> --pubkey <verify.pub> --data-dir <DIR> [--channel stable] [--approve]
";

pub fn run(args: &[String]) -> i32 {
    match dispatch(args) {
        Ok(()) => 0,
        Err(CliError::Usage(msg)) => {
            eprintln!("{msg}\n\n{USAGE}");
            2
        }
        Err(CliError::Failed(msg)) => {
            eprintln!("error: {msg}");
            1
        }
    }
}

#[derive(Debug)]
enum CliError {
    Usage(String),
    Failed(String),
}

fn fail(msg: impl std::fmt::Display) -> CliError {
    CliError::Failed(msg.to_string())
}

fn dispatch(args: &[String]) -> Result<(), CliError> {
    let cmd = args
        .first()
        .ok_or_else(|| CliError::Usage("missing command".into()))?;
    let rest = &args[1..];
    match cmd.as_str() {
        "validate" => cmd_validate(rest),
        "keygen" => cmd_keygen(rest),
        "package" => cmd_package(rest),
        "sign" => cmd_sign(rest),
        "install" => cmd_install(rest),
        "addons" => cmd_addons(rest),
        "enable" | "disable" => cmd_set_enabled(cmd == "enable", rest),
        "uninstall" => cmd_uninstall(rest),
        "browse" => cmd_browse(rest),
        "resolve" => cmd_resolve(rest),
        "play" => cmd_play(rest),
        "diagnostics" => cmd_diagnostics(rest),
        "secret-set" => cmd_secret_set(rest),
        "profile-keygen" => cmd_profile_keygen(rest),
        "profile-export" => cmd_profile_export(rest),
        "profile-import" => cmd_profile_import(rest),
        "profile-restore" => cmd_profile_restore(rest),
        "repo-index" => cmd_repo_index(rest),
        "repo-check" => cmd_repo_check(rest),
        "repo-install" => cmd_repo_install(rest),
        other => Err(CliError::Usage(format!("unknown command: {other}"))),
    }
}

// ---- argument helpers ----

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn positional(args: &[String]) -> Vec<&String> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a.starts_with("--") || a == "-o" {
            skip = a != "--approve" && a != "--purge";
            continue;
        }
        out.push(a);
    }
    out
}

fn require_data_dir(args: &[String]) -> Result<PathBuf, CliError> {
    flag_value(args, "--data-dir")
        .map(PathBuf::from)
        .ok_or_else(|| CliError::Usage("missing --data-dir".into()))
}

// ---- state ----

fn open_db(data_dir: &Path) -> Result<Arc<Database>, CliError> {
    std::fs::create_dir_all(data_dir).map_err(fail)?;
    Ok(Arc::new(
        Database::open(&data_dir.join("rvah.sqlite")).map_err(fail)?,
    ))
}

fn open_manager(data_dir: &Path) -> Result<(Arc<Database>, AddonManager), CliError> {
    let db = open_db(data_dir)?;
    let manager = AddonManager::new(Arc::clone(&db), data_dir.join("addons"));
    Ok((db, manager))
}

/// The same encrypted file vault the desktop app opens for this data dir.
fn open_vault(data_dir: &Path) -> Result<Arc<dyn SecretVault>, CliError> {
    std::fs::create_dir_all(data_dir).map_err(fail)?;
    Ok(Arc::new(
        EncryptedFileVault::open(data_dir.join("secrets.vault"), data_dir.join("vault.key"))
            .map_err(fail)?,
    ))
}

fn capability_from_str(s: &str) -> Option<Capability> {
    match s {
        "catalog" => Some(Capability::Catalog),
        "search" => Some(Capability::Search),
        "resolve" => Some(Capability::Resolve),
        "auth" => Some(Capability::Auth),
        "account_status" | "accountstatus" => Some(Capability::AccountStatus),
        _ => None,
    }
}

/// The simulator (FR-027): every installed add-on is driven by the in-process
/// echo fixture provider, gated by the capabilities it declared at install.
fn open_core(data_dir: &Path) -> Result<AppCore<MockPlayer>, CliError> {
    let (db, manager) = open_manager(data_dir)?;
    // Same vault files as the desktop app, so `secret-set` state is shared.
    let vault = open_vault(data_dir)?;
    let mut core = AppCore::new(manager, db, vault, MockPlayer::new());
    for rec in core.db().list_addons().map_err(fail)? {
        let caps = rec
            .capabilities
            .iter()
            .filter_map(|c| capability_from_str(c))
            .collect();
        let provider: Arc<dyn AddonProvider + Send + Sync> = Arc::new(CatalogEchoProvider);
        core.register_runtime(
            rec.id,
            Box::new(InProcessRuntime::new(provider, caps)),
            Arc::new(NoopHost::default()),
        );
    }
    Ok(core)
}

// ---- key/signature file formats (hex) ----

fn read_signing_key(path: &Path) -> Result<SigningKey, CliError> {
    let bytes = read_hex_file(path, 32)?;
    Ok(SigningKey::from_bytes(&bytes.try_into().unwrap()))
}

fn read_verifying_key(path: &Path) -> Result<VerifyingKey, CliError> {
    let bytes = read_hex_file(path, 32)?;
    VerifyingKey::from_bytes(&bytes.try_into().unwrap())
        .map_err(|e| fail(format!("invalid public key: {e}")))
}

fn read_signature(path: &Path) -> Result<[u8; 64], CliError> {
    let bytes = read_hex_file(path, 64)?;
    Ok(bytes.try_into().unwrap())
}

fn read_hex_file(path: &Path, expect_len: usize) -> Result<Vec<u8>, CliError> {
    let text =
        std::fs::read_to_string(path).map_err(|e| fail(format!("read {}: {e}", path.display())))?;
    let bytes = hex::decode(text.trim()).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    if bytes.len() != expect_len {
        return Err(fail(format!(
            "{}: expected {expect_len} bytes, got {}",
            path.display(),
            bytes.len()
        )));
    }
    Ok(bytes)
}

// ---- commands ----

fn cmd_validate(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [path] = pos.as_slice() else {
        return Err(CliError::Usage("validate takes one manifest path".into()));
    };
    let text = std::fs::read_to_string(path).map_err(fail)?;
    let manifest = Manifest::parse(&text).map_err(|e| fail(format!("invalid manifest: {e}")))?;
    if !manifest.is_sdk_compatible() {
        return Err(fail(format!(
            "manifest sdk range {} does not include host SDK {}",
            manifest.addon.sdk,
            rvah_addon_host::HOST_SDK_VERSION
        )));
    }
    println!("OK: {} v{}", manifest.addon.id, manifest.addon.version);
    Ok(())
}

fn cmd_keygen(args: &[String]) -> Result<(), CliError> {
    let out = flag_value(args, "-o").ok_or_else(|| CliError::Usage("keygen needs -o".into()))?;
    let dir = PathBuf::from(out);
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let (signing, verifying) = keygen();
    std::fs::write(dir.join("signing.key"), hex::encode(signing.to_bytes())).map_err(fail)?;
    std::fs::write(dir.join("verify.pub"), hex::encode(verifying.to_bytes())).map_err(fail)?;
    println!("wrote {}/signing.key and verify.pub", dir.display());
    Ok(())
}

fn cmd_package(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [addon_dir] = pos.as_slice() else {
        return Err(CliError::Usage("package takes one add-on directory".into()));
    };
    let out = flag_value(args, "-o").ok_or_else(|| CliError::Usage("package needs -o".into()))?;
    let key_path =
        flag_value(args, "--key").ok_or_else(|| CliError::Usage("package needs --key".into()))?;
    let key = read_signing_key(Path::new(&key_path))?;
    let out = PathBuf::from(out);
    let hash = package_dir(Path::new(addon_dir), &out).map_err(fail)?;
    let sig = sign_package(&out, &key).map_err(fail)?;
    let sig_path = format!("{}.sig", out.display());
    std::fs::write(&sig_path, hex::encode(sig)).map_err(fail)?;
    println!("packaged {} (sha256 {})", out.display(), hex::encode(hash));
    println!("signature {sig_path}");
    Ok(())
}

/// Sign existing package bytes without repacking them. This preserves the
/// exact digest recorded in an exported recovery profile.
fn cmd_sign(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [package] = pos.as_slice() else {
        return Err(CliError::Usage("sign takes one .rvah package path".into()));
    };
    let key_path =
        flag_value(args, "--key").ok_or_else(|| CliError::Usage("sign needs --key".into()))?;
    let package = PathBuf::from(package.as_str());
    let key = read_signing_key(Path::new(&key_path))?;
    let signature = sign_package(&package, &key).map_err(fail)?;
    let signature_path = format!("{}.sig", package.display());
    std::fs::write(&signature_path, hex::encode(signature)).map_err(fail)?;
    println!("signed {} -> {signature_path}", package.display());
    Ok(())
}

fn cmd_install(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [pkg] = pos.as_slice() else {
        return Err(CliError::Usage("install takes one package path".into()));
    };
    let pkg = PathBuf::from(pkg.as_str());
    let pubkey_path = flag_value(args, "--pubkey")
        .ok_or_else(|| CliError::Usage("install needs --pubkey".into()))?;
    let data_dir = require_data_dir(args)?;
    let pubkey = read_verifying_key(Path::new(&pubkey_path))?;
    let sig = read_signature(Path::new(&format!("{}.sig", pkg.display())))?;
    // Never parse an unverified package (TC-SEC-001).
    rvah_addon_host::verify_package(&pkg, &sig, &pubkey).map_err(fail)?;

    // Show the permission grant before deciding (FR-005).
    let manifest_bytes = read_package_file(&pkg, "manifest.toml").map_err(fail)?;
    let manifest = Manifest::parse(&String::from_utf8(manifest_bytes).map_err(fail)?)
        .map_err(|e| fail(format!("invalid manifest: {e}")))?;
    println!(
        "{} v{} requests:",
        manifest.addon.id, manifest.addon.version
    );
    println!("  network: {:?}", manifest.permissions.network);
    println!("  storage: {} bytes", manifest.permissions.storage_bytes);
    println!("  secrets: {:?}", manifest.permissions.secrets);

    if !has_flag(args, "--approve") {
        return Err(fail("permissions not approved; re-run with --approve"));
    }
    let (_db, manager) = open_manager(&data_dir)?;
    let installed = manager
        .install(&pkg, &sig, &pubkey, InstallDecision::Approve)
        .map_err(fail)?;
    println!("installed {} v{}", installed.id, installed.version);
    Ok(())
}

fn cmd_addons(args: &[String]) -> Result<(), CliError> {
    let data_dir = require_data_dir(args)?;
    let db = open_db(&data_dir)?;
    let addons = db.list_addons().map_err(fail)?;
    if addons.is_empty() {
        println!("no add-ons installed");
    }
    for a in addons {
        println!(
            "{}\t{}\t{:?}\t[{}]",
            a.id,
            a.version,
            a.status,
            a.capabilities.join(",")
        );
    }
    Ok(())
}

fn cmd_set_enabled(enable: bool, args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [id] = pos.as_slice() else {
        return Err(CliError::Usage("expected one add-on id".into()));
    };
    let data_dir = require_data_dir(args)?;
    let (_db, manager) = open_manager(&data_dir)?;
    if enable {
        manager.enable(id).map_err(fail)?;
    } else {
        manager.disable(id).map_err(fail)?;
    }
    println!("{} {}", if enable { "enabled" } else { "disabled" }, id);
    Ok(())
}

fn cmd_uninstall(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [id] = pos.as_slice() else {
        return Err(CliError::Usage("uninstall takes one add-on id".into()));
    };
    let data_dir = require_data_dir(args)?;
    let purge = has_flag(args, "--purge");
    let (_db, manager) = open_manager(&data_dir)?;
    manager.uninstall(id, purge).map_err(fail)?;
    println!(
        "uninstalled {id}{}",
        if purge { " (data purged)" } else { "" }
    );
    Ok(())
}

/// Store an add-on secret (FR-083) in the data dir's vault — the value is
/// read from stdin so tokens stay out of argv and shell history.
fn cmd_secret_set(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [id, name] = pos.as_slice() else {
        return Err(CliError::Usage(
            "secret-set takes an add-on id and a secret name".into(),
        ));
    };
    let data_dir = require_data_dir(args)?;
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        eprint!("value for {name} (one line, Enter to finish): ");
    }
    // One line is the value: works for interactive paste-and-Enter and for
    // `printf '%s' "$TOKEN" | rvah secret-set …` alike.
    let mut value = String::new();
    std::io::stdin().read_line(&mut value).map_err(fail)?;
    store_secret(&data_dir, id, name, value.trim())?;
    println!("stored secret {name} for {id}");
    Ok(())
}

fn store_secret(data_dir: &Path, id: &str, name: &str, value: &str) -> Result<(), CliError> {
    if value.is_empty() {
        return Err(CliError::Usage("empty secret value on stdin".into()));
    }
    open_vault(data_dir)?.set(id, name, value).map_err(fail)
}

// ---- portable encrypted profiles ----

fn profile_key(args: &[String]) -> Result<rvah_profile::ProfileKey, CliError> {
    let path = flag_value(args, "--key")
        .ok_or_else(|| CliError::Usage("missing --key <profile.key>".into()))?;
    let value = std::fs::read_to_string(&path)
        .map_err(|error| fail(format!("read profile key {path}: {error}")))?;
    rvah_profile::ProfileKey::from_hex(&value).map_err(fail)
}

/// Create a new private file without following an existing path. Both the
/// recovery key and encrypted profile default to mode 0600 on Unix.
fn write_private_new(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| fail(format!("create {}: {error}", path.display())))?;
    use std::io::Write;
    file.write_all(bytes)
        .map_err(|error| fail(format!("write {}: {error}", path.display())))?;
    file.sync_all()
        .map_err(|error| fail(format!("sync {}: {error}", path.display())))
}

fn cmd_profile_keygen(args: &[String]) -> Result<(), CliError> {
    if !positional(args).is_empty() {
        return Err(CliError::Usage(
            "profile-keygen takes no positional arguments".into(),
        ));
    }
    let output =
        flag_value(args, "-o").ok_or_else(|| CliError::Usage("profile-keygen needs -o".into()))?;
    let key = rvah_profile::ProfileKey::generate();
    write_private_new(Path::new(&output), format!("{}\n", key.to_hex()).as_bytes())?;
    println!("wrote profile recovery key {output}");
    println!("keep it separate from profile bundles and never commit it");
    Ok(())
}

fn cmd_profile_export(args: &[String]) -> Result<(), CliError> {
    if !positional(args).is_empty() {
        return Err(CliError::Usage(
            "profile-export takes no positional arguments".into(),
        ));
    }
    let output =
        flag_value(args, "-o").ok_or_else(|| CliError::Usage("profile-export needs -o".into()))?;
    let data_dir = require_data_dir(args)?;
    let key = profile_key(args)?;
    let db = open_db(&data_dir)?;
    let vault = open_vault(&data_dir)?;
    let profile = rvah_profile::PortableProfile::collect(&db, vault.as_ref()).map_err(fail)?;
    let addon_count = profile.addons.len();
    let bytes = profile.encrypt(&key).map_err(fail)?;
    write_private_new(Path::new(&output), &bytes)?;
    println!("exported {addon_count} add-on profile(s) to {output}");
    Ok(())
}

fn cmd_profile_import(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [bundle] = pos.as_slice() else {
        return Err(CliError::Usage(
            "profile-import takes one .rvah-profile path".into(),
        ));
    };
    let data_dir = require_data_dir(args)?;
    let key = profile_key(args)?;
    let length = std::fs::metadata(bundle)
        .map_err(|error| fail(format!("read profile bundle {bundle}: {error}")))?
        .len();
    if length > 512 * 1024 {
        return Err(fail(
            "profile bundle exceeds the 512 KiB portable-profile limit",
        ));
    }
    let bytes = std::fs::read(bundle)
        .map_err(|error| fail(format!("read profile bundle {bundle}: {error}")))?;
    let profile = rvah_profile::PortableProfile::decrypt(&bytes, &key).map_err(fail)?;
    let db = open_db(&data_dir)?;
    let vault = open_vault(&data_dir)?;
    let summary = profile.apply(&db, vault.as_ref()).map_err(fail)?;
    println!(
        "imported {} add-on profile(s): {} setting(s), {} secret(s)",
        summary.addons, summary.settings, summary.secrets
    );
    Ok(())
}

/// Recreate the signed add-on set described by a profile, then overlay its
/// settings and credentials. Repository trust and permission approval are
/// deliberately target-device decisions and are never copied from the source.
fn cmd_profile_restore(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [bundle] = pos.as_slice() else {
        return Err(CliError::Usage(
            "profile-restore takes one .rvah-profile path".into(),
        ));
    };
    let data_dir = require_data_dir(args)?;
    let channel = flag_value(args, "--channel").unwrap_or_else(|| "stable".into());
    let key = profile_key(args)?;
    let bytes = std::fs::read(bundle)
        .map_err(|error| fail(format!("read profile bundle {bundle}: {error}")))?;
    let profile = rvah_profile::PortableProfile::decrypt(&bytes, &key).map_err(fail)?;
    let (repo, transport) = open_repository(args)?;
    let index = repo.fetch_index(transport.as_ref()).map_err(fail)?;

    let mut plan = Vec::new();
    for (addon_id, addon) in &profile.addons {
        let recipe = addon.restore.as_ref().ok_or_else(|| {
            fail(format!(
                "{addon_id} has no signed-package restore recipe; install it manually before profile-import"
            ))
        })?;
        let entry = index
            .addons
            .iter()
            .find(|entry| {
                entry.id == *addon_id
                    && entry.channel == channel
                    && entry.version.to_string() == addon.source_version
            })
            .ok_or_else(|| {
                fail(format!(
                    "{addon_id} v{} is not present in repository channel {channel}",
                    addon.source_version
                ))
            })?;
        if !entry
            .sha256
            .eq_ignore_ascii_case(recipe.package_sha256.trim())
        {
            return Err(fail(format!(
                "{addon_id} v{} package hash differs from the encrypted restore recipe",
                addon.source_version
            )));
        }
        println!(
            "restore\t{}\t{}\t{}\t{}",
            addon_id,
            addon.source_version,
            if recipe.enabled {
                "enabled"
            } else {
                "disabled"
            },
            entry.sha256
        );
        plan.push((entry.clone(), recipe.enabled));
    }

    if !has_flag(args, "--approve") {
        return Err(fail(
            "restore plan not approved; inspect it and re-run with --approve",
        ));
    }

    let (db, manager) = open_manager(&data_dir)?;
    let work = data_dir.join("downloads");
    std::fs::create_dir_all(&work).map_err(fail)?;
    for (entry, enabled) in &plan {
        let already_current = db
            .get_addon(&entry.id)
            .map_err(fail)?
            .is_some_and(|installed| installed.package_hash.eq_ignore_ascii_case(&entry.sha256));
        if already_current {
            println!("already-installed\t{}\t{}", entry.id, entry.version);
        } else {
            let installed = repo
                .install_entry(
                    transport.as_ref(),
                    entry,
                    &manager,
                    &work,
                    InstallDecision::Approve,
                )
                .map_err(fail)?;
            println!("installed\t{}\t{}", installed.id, installed.version);
        }
        if !enabled {
            manager.disable(&entry.id).map_err(fail)?;
        }
    }

    let vault = open_vault(&data_dir)?;
    let summary = profile.apply(db.as_ref(), vault.as_ref()).map_err(fail)?;
    println!(
        "restored {} add-on(s): {} setting(s), {} secret(s)",
        summary.addons, summary.settings, summary.secrets
    );
    Ok(())
}

fn cmd_browse(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let (id, path) = match pos.as_slice() {
        [id] => (id, None),
        [id, path] => (id, Some(path.to_string())),
        _ => {
            return Err(CliError::Usage(
                "browse takes an id and optional path".into(),
            ))
        }
    };
    let data_dir = require_data_dir(args)?;
    let mut core = open_core(&data_dir)?;
    let page = core.browse(id, path, None).map_err(fail)?;
    for item in &page.items {
        match item {
            PageItem::Directory(d) => println!("dir\t{}\t{}", d.title, d.path),
            PageItem::Media(m) => println!("media\t{}\t{}", m.title, m.id),
        }
    }
    if let Some(cursor) = &page.cursor_next {
        println!("next-cursor\t{cursor}");
    }
    Ok(())
}

fn cmd_resolve(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [id, item_id] = pos.as_slice() else {
        return Err(CliError::Usage("resolve takes an id and item-id".into()));
    };
    let data_dir = require_data_dir(args)?;
    let core = open_core(&data_dir)?;
    // Use the runtime directly so all candidate sources can be shown.
    let manifest_caps = core
        .db()
        .get_addon(id)
        .map_err(fail)?
        .ok_or_else(|| fail(format!("add-on not installed: {id}")))?;
    let caps = manifest_caps
        .capabilities
        .iter()
        .filter_map(|c| capability_from_str(c))
        .collect();
    let runtime = InProcessRuntime::new(Arc::new(CatalogEchoProvider), caps);
    let ctx = rvah_addon_host::InvocationCtx {
        timeout: std::time::Duration::from_secs(2),
        host: Arc::new(NoopHost::default()),
        fuel: None,
    };
    use rvah_addon_host::{AddonOp, AddonResponse, AddonRuntime};
    let resp = runtime
        .invoke(
            AddonOp::Resolve {
                item_id: item_id.to_string(),
                source_id: None,
            },
            &ctx,
        )
        .map_err(|e| fail(format!("resolve failed: {e}")))?;
    let AddonResponse::Resolve(result) = resp else {
        return Err(fail("provider returned unexpected response"));
    };
    match result {
        ResolveResult::Playables(sources) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            for s in sources {
                match validate_source(&s, now) {
                    Ok(()) => println!(
                        "source\t{}\t{:?}\t{}",
                        s.url,
                        s.protocol,
                        s.quality.as_deref().unwrap_or("-")
                    ),
                    Err(r) => println!("rejected\t{}\t{r}", s.url),
                }
            }
        }
        ResolveResult::AuthRequired { provider_hint } => {
            println!("auth-required\t{provider_hint}")
        }
        ResolveResult::Unavailable { reason, refused } => {
            println!(
                "{}\t{reason}",
                if refused { "refused" } else { "unavailable" }
            )
        }
    }
    Ok(())
}

fn cmd_play(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [id, item_id] = pos.as_slice() else {
        return Err(CliError::Usage("play takes an id and item-id".into()));
    };
    let data_dir = require_data_dir(args)?;
    let mut core = open_core(&data_dir)?;
    let session = core.resolve_and_play(id, item_id).map_err(fail)?;
    println!("playing\t{}", session.source.url);

    // Mock playback: script a deterministic session through the mock backend.
    core.player
        .backend_mut()
        .script_events([PlayerEvent::Loaded {
            duration_secs: 100.0,
        }]);
    core.tick_playback().map_err(fail)?;
    core.player.play().map_err(|e| fail(e.message))?;
    core.player.backend_mut().script_events([
        PlayerEvent::Progress {
            position_secs: 25.0,
        },
        PlayerEvent::Progress {
            position_secs: 50.0,
        },
        PlayerEvent::Progress {
            position_secs: 95.0,
        },
        PlayerEvent::Ended,
    ]);
    for event in core.tick_playback().map_err(fail)? {
        match event {
            PlayerEvent::Progress { position_secs } => println!("progress\t{position_secs}"),
            PlayerEvent::Ended => println!("ended"),
            other => println!("event\t{other:?}"),
        }
    }
    let ws = core
        .db()
        .get_watch_state(id, item_id)
        .map_err(fail)?
        .ok_or_else(|| fail("no watch state persisted"))?;
    println!(
        "watch-state\tposition={} watched={}",
        ws.position_secs, ws.watched
    );
    Ok(())
}

fn cmd_diagnostics(args: &[String]) -> Result<(), CliError> {
    let data_dir = require_data_dir(args)?;
    let db = open_db(&data_dir)?;
    // Defense in depth: events are redacted at write time by the host bridge,
    // and pattern-scrubbed again before display (FR-103, TC-SEC-003).
    let redactor = Redactor::new();
    for e in db.recent_events(50).map_err(fail)? {
        println!(
            "{}\t{}\t{}\t{}",
            e.level,
            e.addon_id.as_deref().unwrap_or("-"),
            e.code,
            redactor.redact(&e.message)
        );
    }
    Ok(())
}

// ---- repository workflow (FR-008, Phase 4) ----

/// All values of a repeatable flag, e.g. `--channel a=beta --channel b=beta`.
fn flag_values(args: &[String], name: &str) -> Vec<String> {
    args.iter()
        .enumerate()
        .filter(|(_, a)| *a == name)
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect()
}

/// Publisher side: scan packaged add-ons and emit a signed index.
fn cmd_repo_index(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [packages_dir] = pos.as_slice() else {
        return Err(CliError::Usage(
            "repo-index takes one packages directory".into(),
        ));
    };
    let out =
        flag_value(args, "-o").ok_or_else(|| CliError::Usage("repo-index needs -o".into()))?;
    let key_path = flag_value(args, "--key")
        .ok_or_else(|| CliError::Usage("repo-index needs --key".into()))?;
    let base_url = flag_value(args, "--base-url");
    let key = read_signing_key(Path::new(&key_path))?;

    let mut channel_overrides = std::collections::BTreeMap::new();
    for spec in flag_values(args, "--channel") {
        let (id, channel) = spec
            .split_once('=')
            .ok_or_else(|| CliError::Usage(format!("--channel expects <id>=<channel>: {spec}")))?;
        channel_overrides.insert(id.to_string(), channel.to_string());
    }

    let mut entries = Vec::new();
    let dir = std::fs::read_dir(packages_dir).map_err(fail)?;
    for item in dir {
        let path = item.map_err(fail)?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rvah") {
            continue;
        }
        let manifest_bytes = read_package_file(&path, "manifest.toml").map_err(fail)?;
        let manifest = Manifest::parse(&String::from_utf8(manifest_bytes).map_err(fail)?)
            .map_err(|e| fail(format!("{}: {e}", path.display())))?;
        let hash = rvah_addon_host::sha256_file(&path).map_err(fail)?;
        let sig = read_signature(Path::new(&format!("{}.sig", path.display())))?;
        let file_name = path.file_name().unwrap().to_string_lossy().to_string();
        let url = match &base_url {
            Some(base) => format!("{}/{}", base.trim_end_matches('/'), file_name),
            None => path
                .canonicalize()
                .map_err(fail)?
                .to_string_lossy()
                .to_string(),
        };
        entries.push(rvah_repo::RepoEntry {
            channel: channel_overrides
                .get(&manifest.addon.id)
                .cloned()
                .unwrap_or_else(|| "stable".into()),
            id: manifest.addon.id,
            version: manifest.addon.version,
            url,
            sha256: hex::encode(hash),
            sig: hex::encode(sig),
            deprecated: None,
        });
    }
    if entries.is_empty() {
        return Err(fail(format!("no .rvah packages found in {packages_dir}")));
    }
    let count = entries.len();
    let (index_bytes, index_sig) = rvah_repo::build_index("rvah-repo", entries, &key);
    std::fs::write(&out, index_bytes).map_err(fail)?;
    std::fs::write(format!("{out}.sig"), index_sig).map_err(fail)?;
    println!("indexed {count} package(s) -> {out} (+ .sig)");
    Ok(())
}

fn open_repository(
    args: &[String],
) -> Result<(rvah_repo::Repository, Box<dyn rvah_net::Transport>), CliError> {
    let index_url =
        flag_value(args, "--index").ok_or_else(|| CliError::Usage("missing --index".into()))?;
    let pubkey_path =
        flag_value(args, "--pubkey").ok_or_else(|| CliError::Usage("missing --pubkey".into()))?;
    let pubkey = read_verifying_key(Path::new(&pubkey_path))?;
    let transport = rvah_repo::transport_for(&index_url);
    Ok((rvah_repo::Repository::new(index_url, pubkey), transport))
}

/// Consumer side: report available updates and deprecation notices.
fn cmd_repo_check(args: &[String]) -> Result<(), CliError> {
    let data_dir = require_data_dir(args)?;
    let channel = flag_value(args, "--channel").unwrap_or_else(|| "stable".into());
    let (repo, transport) = open_repository(args)?;
    let db = open_db(&data_dir)?;
    let index = repo.fetch_index(transport.as_ref()).map_err(fail)?;
    let updates = rvah_repo::Repository::check_updates(&index, &db, &channel).map_err(fail)?;
    if updates.is_empty() {
        println!("up-to-date ({channel})");
    }
    for update in updates {
        if let Some(notice) = &update.deprecated {
            println!("deprecated\t{}\t{notice}", update.id);
        }
        if update.available.to_string() != update.installed {
            println!(
                "update\t{}\t{} -> {}",
                update.id, update.installed, update.available
            );
        }
    }
    Ok(())
}

/// Consumer side: install or update one add-on from the repository.
fn cmd_repo_install(args: &[String]) -> Result<(), CliError> {
    let pos = positional(args);
    let [addon_id] = pos.as_slice() else {
        return Err(CliError::Usage("repo-install takes one add-on id".into()));
    };
    let data_dir = require_data_dir(args)?;
    let channel = flag_value(args, "--channel").unwrap_or_else(|| "stable".into());
    if !has_flag(args, "--approve") {
        return Err(fail("permissions not approved; re-run with --approve"));
    }
    let (repo, transport) = open_repository(args)?;
    let (_db, manager) = open_manager(&data_dir)?;
    let index = repo.fetch_index(transport.as_ref()).map_err(fail)?;
    let entry = index
        .addons
        .iter()
        .filter(|e| e.id == **addon_id && e.channel == channel)
        .max_by(|a, b| a.version.cmp(&b.version))
        .ok_or_else(|| fail(format!("{addon_id} not found in channel {channel}")))?;
    if let Some(notice) = &entry.deprecated {
        eprintln!("warning: {addon_id} is deprecated: {notice}");
    }
    let work = data_dir.join("downloads");
    std::fs::create_dir_all(&work).map_err(fail)?;
    let installed = repo
        .install_entry(
            transport.as_ref(),
            entry,
            &manager,
            &work,
            InstallDecision::Approve,
        )
        .map_err(fail)?;
    println!(
        "installed {} v{} from repo",
        installed.id, installed.version
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_secret_shares_the_app_vault_files() {
        let tmp = tempfile::tempdir().unwrap();
        store_secret(tmp.path(), "com.example.rd", "api_token", "tok-123").unwrap();
        // A fresh open over the same files (what the desktop app does) sees it.
        let vault = open_vault(tmp.path()).unwrap();
        assert_eq!(
            vault.get("com.example.rd", "api_token").unwrap().as_deref(),
            Some("tok-123")
        );
        // Empty values are refused.
        assert!(store_secret(tmp.path(), "com.example.rd", "api_token", "").is_err());
    }
}
