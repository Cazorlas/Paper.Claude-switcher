//! The live account is the one the login's own ids name.
//!
//! Claude Code 2.1.329+ writes `accountUuid` / `organizationUuid` into
//! `claudeAiOauth` in `.credentials.json`. When another tool relabels
//! `.claude.json` (`oauthAccount` says A while the credentials hold B's
//! tokens), the login's ids decide who is live, and one account's tokens are
//! never written into another account's profile.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use claude_switch::claude_store::{ClaudePaths, LockOptions, SwitchOutcome, read_live, save_current, switch_to};
use claude_switch::claude_usage::{AccountInfo, Profile, active_alias};
use serde_json::{Value, json};
use tempfile::TempDir;

// Fixtures stay in the worktree and never consult the real home.
fn temp_dir() -> TempDir {
    tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
}

// `active_alias` reads the app home from the process environment.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn lock_options() -> LockOptions {
    LockOptions {
        timeout: Duration::from_secs(9),
        credentials_stale: Duration::from_secs(60),
        config_stale: Duration::from_secs(10),
    }
}

/// Tokens of one login. `ids` adds the login's own `accountUuid` /
/// `organizationUuid`, as Claude Code 2.1.329+ writes them.
fn oauth(label: &str, ids: Option<(&str, &str)>) -> Value {
    let mut value = json!({
        "accessToken": format!("fake-access-{label}"),
        "refreshToken": format!("fake-refresh-{label}"),
        "expiresAt": 1_800_000_000_000_u64,
        "refreshTokenExpiresAt": 1_900_000_000_000_u64,
        "scopes": ["user:inference", "user:profile"],
        "subscriptionType": "pro",
        "rateLimitTier": "default_claude_ai"
    });
    if let Some((account, org)) = ids {
        value["accountUuid"] = json!(account);
        value["organizationUuid"] = json!(org);
    }
    value
}

fn account(uuid: &str, org: &str, email: &str) -> Value {
    json!({
        "accountUuid": uuid,
        "emailAddress": email,
        "organizationUuid": org,
        "displayName": format!("Test {uuid}")
    })
}

fn account_a() -> Value { account("U-a", "O-a", "a@x.com") }
fn account_b() -> Value { account("U-b", "O-b", "b@x.com") }
fn account_c() -> Value { account("U-c", "O-c", "c@x.com") }

fn machine_oauth() -> Value {
    json!({"local-server": {"accessToken": "fake-machine-token"}})
}

fn config_with(account: &Value) -> Value {
    json!({
        "oauthAccount": account,
        "projects": {"/test/project": {"allowedTools": ["Read"]}},
        "numStartups": 5
    })
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

struct Fixture {
    root: TempDir,
    paths: ClaudePaths,
    app_home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = temp_dir();
        let home = root.path().join("home");
        let config_home = home.join(".claude");
        fs::create_dir_all(&config_home).unwrap();
        let paths = ClaudePaths {
            credentials: config_home.join(".credentials.json"),
            global_config: home.join(".claude.json"),
            config_home,
        };
        let app_home = root.path().join("app");
        fs::create_dir_all(&app_home).unwrap();
        Self { root, paths, app_home }
    }

    fn seed_live(&self, oauth: &Value, account: &Value) {
        write_json(&self.paths.credentials, &json!({"claudeAiOauth": oauth, "mcpOAuth": machine_oauth()}));
        write_json(&self.paths.global_config, &config_with(account));
    }

    fn seed_profile(&self, alias: &str, oauth: &Value, account: &Value) {
        let dir = self.profile_dir(alias);
        write_json(&dir.join("credentials.json"), &json!({"claudeAiOauth": oauth}));
        write_json(&dir.join("account.json"), account);
    }

    fn profile_dir(&self, alias: &str) -> PathBuf {
        self.app_home.join("profiles").join(alias)
    }

    fn mark_current(&self, alias: &str) {
        fs::write(self.app_home.join("current"), alias).unwrap();
    }

    fn current(&self) -> String {
        fs::read_to_string(self.app_home.join("current")).unwrap().trim().to_owned()
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                entries.insert(relative, None);
                visit(root, &path, entries);
            } else {
                entries.insert(relative, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

/// The tokens Claude Code holds: B's login, with B's own ids.
fn live_b_oauth() -> Value {
    oauth("live-b", Some(("U-b", "O-b")))
}

/// Profiles a, b, c saved; `current` says a; the config was relabelled to A
/// while the credentials hold B's login (ids U-b / O-b).
fn mismatch_fixture() -> Fixture {
    let f = Fixture::new();
    f.seed_profile("a", &oauth("a", Some(("U-a", "O-a"))), &account_a());
    f.seed_profile("b", &oauth("b", Some(("U-b", "O-b"))), &account_b());
    f.seed_profile("c", &oauth("c", Some(("U-c", "O-c"))), &account_c());
    f.mark_current("a");
    f.seed_live(&live_b_oauth(), &account_a());
    f
}

fn usage_profile(f: &Fixture, alias: &str, uuid: &str) -> Profile {
    Profile {
        alias: alias.to_owned(),
        dir: f.profile_dir(alias),
        info: AccountInfo { account_id: Some(uuid.to_owned()), ..Default::default() },
    }
}

/// Runs `active_alias` with the fixture's app home as the process app home.
fn active_alias_in(f: &Fixture) -> Option<String> {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: every test in this binary that reads the environment holds ENV_LOCK.
    unsafe { std::env::set_var("PAPER_CLAUDE_SWITCH_HOME", &f.app_home) };
    let profiles = vec![
        usage_profile(f, "a", "U-a"),
        usage_profile(f, "b", "U-b"),
        usage_profile(f, "c", "U-c"),
    ];
    let live = read_live(&f.paths).unwrap();
    active_alias(&profiles, live.as_ref()).unwrap()
}

// 1. The login's own ids name the owner; the disagreement is visible.
#[test]
fn read_live_owner_is_the_login_ids_account() {
    let f = mismatch_fixture();
    let live = read_live(&f.paths).unwrap().expect("a live account");
    assert_eq!(live.owner_uuid(), "U-b", "the login's accountUuid names the owner");
    assert!(!live.labels_agree(), "config says U-a, login says U-b: labels disagree");
}

// 2. Usage marks the owner active, not the config's label.
#[test]
fn active_alias_follows_the_login_ids() {
    let f = mismatch_fixture();
    assert_eq!(active_alias_in(&f), Some("b".to_owned()));
}

// 3. Switching away stages the live tokens into the owner's profile only.
#[test]
fn switch_on_mismatch_saves_live_tokens_into_the_owner_profile() {
    let f = mismatch_fixture();
    let a_before = snapshot(&f.profile_dir("a"));
    let b_account_before = fs::read(f.profile_dir("b").join("account.json")).unwrap();
    let outcome = switch_to(&f.paths, &f.app_home, "c", &lock_options()).unwrap();
    assert_eq!(outcome, SwitchOutcome::Switched { from: Some("b".into()), to: "c".into() });
    assert_eq!(snapshot(&f.profile_dir("a")), a_before, "profile a must not receive B's tokens");
    assert_eq!(read_json(&f.profile_dir("b").join("credentials.json")), json!({"claudeAiOauth": live_b_oauth()}));
    assert_eq!(fs::read(f.profile_dir("b").join("account.json")).unwrap(), b_account_before,
        "profile b's account must not be overwritten with the config's account");
    let c_oauth = oauth("c", Some(("U-c", "O-c")));
    assert_eq!(read_json(&f.paths.credentials), json!({"claudeAiOauth": c_oauth, "mcpOAuth": machine_oauth()}));
    assert_eq!(read_json(&f.paths.global_config), config_with(&account_c()));
    assert_eq!(f.current(), "c");
}

// 4. The owner has no saved profile: switch anyway, write no profile.
#[test]
fn switch_on_mismatch_with_unsaved_owner_writes_no_profile() {
    let f = Fixture::new();
    f.seed_profile("a", &oauth("a", Some(("U-a", "O-a"))), &account_a());
    f.seed_profile("c", &oauth("c", Some(("U-c", "O-c"))), &account_c());
    f.mark_current("a");
    f.seed_live(&live_b_oauth(), &account_a());
    let profiles_before = snapshot(&f.app_home.join("profiles"));
    let outcome = switch_to(&f.paths, &f.app_home, "c", &lock_options()).unwrap();
    assert_eq!(outcome, SwitchOutcome::Switched { from: None, to: "c".into() });
    assert_eq!(snapshot(&f.app_home.join("profiles")), profiles_before, "no profile may be written");
    let c_oauth = oauth("c", Some(("U-c", "O-c")));
    assert_eq!(read_json(&f.paths.credentials), json!({"claudeAiOauth": c_oauth, "mcpOAuth": machine_oauth()}));
    assert_eq!(read_json(&f.paths.global_config), config_with(&account_c()));
}

// 5. The login already is b.
#[test]
fn switch_to_the_login_owner_is_already_active() {
    let f = mismatch_fixture();
    let before = snapshot(f.root.path());
    assert_eq!(switch_to(&f.paths, &f.app_home, "b", &lock_options()).unwrap(), SwitchOutcome::AlreadyActive);
    assert_eq!(snapshot(f.root.path()), before);
}

// 6. Older Claude Code writes no ids: the config decides, as before.
#[test]
fn credentials_without_ids_keep_config_behaviour() {
    let f = Fixture::new();
    f.seed_profile("a", &oauth("a", None), &account_a());
    f.seed_profile("b", &oauth("b", None), &account_b());
    f.seed_profile("c", &oauth("c", None), &account_c());
    f.mark_current("a");
    let mut rotated = oauth("a", None);
    rotated["refreshToken"] = json!("fake-rotated-refresh-a");
    f.seed_live(&rotated, &account_a());

    let live = read_live(&f.paths).unwrap().expect("a live account");
    assert_eq!(live.owner_uuid(), "U-a");
    assert_eq!(live.account_uuid, "U-a");
    assert!(live.labels_agree());
    assert_eq!(active_alias_in(&f), Some("a".to_owned()));

    let outcome = switch_to(&f.paths, &f.app_home, "c", &lock_options()).unwrap();
    assert_eq!(outcome, SwitchOutcome::Switched { from: Some("a".into()), to: "c".into() });
    assert_eq!(read_json(&f.profile_dir("a").join("credentials.json")), json!({"claudeAiOauth": rotated}));
    assert_eq!(read_json(&f.profile_dir("a").join("account.json")), account_a());
    assert_eq!(read_json(&f.paths.global_config), config_with(&account_c()));
}

// 7. Saving a relabelled login is refused without touching any profile.
#[test]
fn save_current_on_mismatch_is_refused_without_mutation() {
    let f = mismatch_fixture();
    let before = snapshot(f.root.path());
    let err = save_current(&f.paths, &f.app_home, None, &lock_options()).unwrap_err();
    let message = format!("{err:#}");
    assert!(message.contains("another account than its config names"), "{message}");
    assert!(message.contains("/login"), "should suggest /login in Claude Code: {message}");
    assert_eq!(snapshot(f.root.path()), before);
}

// 8. Login ids equal to the config's: everything as today.
#[test]
fn matching_login_ids_keep_todays_behaviour() {
    let f = Fixture::new();
    f.seed_profile("a", &oauth("a", Some(("U-a", "O-a"))), &account_a());
    f.seed_profile("b", &oauth("b", Some(("U-b", "O-b"))), &account_b());
    f.mark_current("a");
    let mut rotated = oauth("a", Some(("U-a", "O-a")));
    rotated["refreshToken"] = json!("fake-rotated-refresh-a");
    f.seed_live(&rotated, &account_a());

    let live = read_live(&f.paths).unwrap().expect("a live account");
    assert_eq!(live.owner_uuid(), "U-a");
    assert_eq!(live.account_uuid, "U-a");
    assert!(live.labels_agree());
    assert_eq!(active_alias_in(&f), Some("a".to_owned()));

    let outcome = switch_to(&f.paths, &f.app_home, "b", &lock_options()).unwrap();
    assert_eq!(outcome, SwitchOutcome::Switched { from: Some("a".into()), to: "b".into() });
    assert_eq!(read_json(&f.profile_dir("a").join("credentials.json")), json!({"claudeAiOauth": rotated}));
    assert_eq!(read_json(&f.profile_dir("a").join("account.json")), account_a());
    assert_eq!(read_json(&f.paths.global_config), config_with(&account_b()));
}
