use crate::state::{DraftKey, Store};
use crate::widgets::transaction_id;
use egui::Ui;
use isg_protocol::{
    parse_json, ApplyReport, BootGuardStatus, ConfirmParams, Profile, ProfileRequest, Setting,
    TrialPhase, MAX_FRAME,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

const LIST: &str = "profiles.list";
const CHANGE: &str = "profiles.change";

#[derive(Default)]
struct Slots {
    name: String,
    file: String,
    staged: BTreeMap<String, Profile>,
}

#[derive(Default)]
pub struct Profiles {
    drafts: BTreeMap<DraftKey, Slots>,
    scope: Option<u64>,
    saved: BTreeMap<String, Profile>,
    list_loaded: bool,
    refresh: bool,
    list_error: Option<String>,
    change: Option<Change>,
    overwrite: Option<(String, Profile)>,
    message: String,
}

enum Change {
    Save(Profile),
    Try(Profile, String),
    Startup(Option<Profile>),
    Maintenance(bool),
    Confirm(String),
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn check_profile(p: &Profile, key: &DraftKey) -> Result<(), String> {
    if p.bdf != key.bdf || p.uuid != key.uuid {
        return Err(format!(
            "Slot {} belongs to {} / {}. Selected GPU is {} / {}.",
            p.name, p.bdf, p.uuid, key.bdf, key.uuid
        ));
    }
    if !matches!(p.version, 1 | 2) {
        return Err(format!("Unsupported profile version {}.", p.version));
    }
    if !valid_name(&p.name) {
        return Err(
            "Invalid slot name. Use 1–64 letters, digits, dots, underscores or hyphens.".into(),
        );
    }
    if !(1..=256).contains(&p.settings.len()) {
        return Err("A slot must contain 1–256 settings.".into());
    }
    let mut fields = BTreeSet::new();
    if p.settings.iter().any(|v| !fields.insert(v.field())) {
        return Err("The file contains a repeated setting.".into());
    }
    Ok(())
}

// Profile and some nested response types allow additive server fields. An imported
// file must not silently lose a setting or misspelled field on its next save.
fn unknown_key<'a>(input: &'a Value, accepted: &Value) -> Option<&'a str> {
    match (input, accepted) {
        (Value::Object(src), Value::Object(dst)) => {
            src.iter().find_map(|(k, v)| match dst.get(k) {
                Some(known) => unknown_key(v, known),
                None => Some(k.as_str()),
            })
        }
        (Value::Array(src), Value::Array(dst)) => {
            src.iter().zip(dst).find_map(|(a, b)| unknown_key(a, b))
        }
        _ => None,
    }
}

fn read_profile(path: &Path, key: &DraftKey) -> Result<Profile, String> {
    if !fs::metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("Select a regular JSON file.".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_FRAME as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_FRAME {
        return Err(format!("Profile exceeds the {MAX_FRAME}-byte input limit."));
    }
    let raw = parse_json(&bytes, 32).map_err(|e| e.to_string())?;
    let p: Profile = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
    if let Some(field) = unknown_key(&raw, &json!(p)) {
        return Err(format!("Unknown profile field {field}."));
    }
    check_profile(&p, key)?;
    Ok(p)
}

fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let result = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

// Preserve an existing file in full if serialization, writing or replacement fails.
fn export_profile(path: &Path, p: &Profile, replace: bool) -> io::Result<()> {
    let mut data = serde_json::to_vec_pretty(p)?;
    data.push(b'\n');
    if !replace {
        return write_new(path, &data);
    }
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Select an existing regular file to replace.",
        ));
    }
    let temp = path.with_file_name(format!(".{}.tmp", transaction_id("profile-export")));
    write_new(&temp, &data)?;
    let result = fs::rename(&temp, path);
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn gate<'a>(store: &'a Store, key: &DraftKey) -> Option<&'a BootGuardStatus> {
    store.bootguard.as_ref().filter(|g| g.device == key.bdf)
}

fn trial_outstanding(store: &Store, key: &DraftKey, g: &BootGuardStatus) -> bool {
    g.pending_transaction.is_some()
        || store
            .watchdog
            .as_ref()
            .is_some_and(|w| w.device == key.bdf && w.transaction.is_some())
        || store
            .status
            .as_ref()
            .is_some_and(|s| DraftKey::from(&s.identity) == *key && s.pending_transaction.is_some())
}

fn confirmable<'a>(store: &'a Store, key: &DraftKey, g: &BootGuardStatus) -> Option<&'a str> {
    let w = store.watchdog.as_ref()?;
    let tx = w.transaction.as_deref()?;
    (w.device == key.bdf
        && w.phase == Some(TrialPhase::Pending)
        && g.pending_transaction.as_deref() == Some(tx)
        && !g.maintenance
        && store.watchdog_remaining_ms().is_some_and(|ms| ms > 0))
    .then_some(tx)
}

impl Change {
    fn send(&self, store: &mut Store, key: &DraftKey, saved: &BTreeMap<String, Profile>) -> bool {
        if !store.can_write() || store.draft_key().as_ref() != Some(key) || store.pending(CHANGE) {
            return false;
        }
        let Some(guard) = gate(store, key) else {
            return false;
        };
        if let Self::Confirm(tx) = self {
            return confirmable(store, key, guard) == Some(tx.as_str())
                && store.request(
                    CHANGE,
                    "confirm",
                    json!(ConfirmParams {
                        device: key.bdf.clone(),
                        transaction: tx.clone()
                    }),
                    true,
                );
        }
        if trial_outstanding(store, key, guard) {
            return false;
        }
        let device = key.bdf.clone();
        let request = match self {
            Self::Save(p) if !guard.maintenance && check_profile(p, key).is_ok() => {
                ProfileRequest::Save { profile: p.clone() }
            }
            Self::Try(p, tx)
                if !guard.maintenance
                    && check_profile(p, key).is_ok()
                    && saved.get(&p.name) == Some(p) =>
            {
                ProfileRequest::Apply {
                    device,
                    name: p.name.clone(),
                    transaction: tx.clone(),
                }
            }
            Self::Startup(Some(p))
                if !guard.maintenance
                    && check_profile(p, key).is_ok()
                    && saved.get(&p.name) == Some(p) =>
            {
                ProfileRequest::SetStartup {
                    device,
                    name: Some(p.name.clone()),
                }
            }
            Self::Startup(None) if !guard.maintenance => {
                ProfileRequest::SetStartup { device, name: None }
            }
            Self::Maintenance(enabled) => ProfileRequest::Maintenance {
                device,
                enabled: *enabled,
            },
            _ => return false,
        };
        store.request(CHANGE, "profile", json!(request), true)
    }

    fn accept(self, value: Value, key: &DraftKey, slots: &mut Slots) -> Result<String, String> {
        if let Some(error) = value.pointer("/error/message").and_then(Value::as_str) {
            return Err(error.into());
        }
        match self {
            Self::Save(sent) => {
                let p: Profile = serde_json::from_value(value).map_err(|e| e.to_string())?;
                check_profile(&p, key)?;
                if p.name != sent.name {
                    return Err("The daemon returned a different slot after saving.".into());
                }
                // A newer import into the same slot remains staged while the previous save completes.
                if slots.staged.get(&sent.name) == Some(&sent) {
                    slots.staged.remove(&sent.name);
                }
                Ok(format!("Saved slot {} on {}.", p.name, p.bdf))
            }
            Self::Try(_, tx) => {
                let r: ApplyReport = serde_json::from_value(value).map_err(|e| e.to_string())?;
                if r.bdf != key.bdf || r.transaction != tx {
                    return Err(
                        "The trial reply does not match this device and transaction.".into(),
                    );
                }
                Ok(format!(
                    "Trial {tx} · {:?}{}",
                    r.outcome,
                    if r.pending_confirmation {
                        " · awaiting confirmation"
                    } else {
                        ""
                    }
                ))
            }
            Self::Startup(p)
                if value.get("device") == Some(&json!(key.bdf))
                    && value.get("startup") == Some(&json!(p.as_ref().map(|p| &p.name))) =>
            {
                Ok(p.map_or_else(
                    || "Startup slot cleared.".into(),
                    |p| format!("Selected {} for startup replay.", p.name),
                ))
            }
            Self::Maintenance(enabled)
                if value.get("device") == Some(&json!(key.bdf))
                    && value.get("maintenance") == Some(&json!(enabled)) =>
            {
                Ok(format!(
                    "Maintenance mode {}.",
                    if enabled { "enabled" } else { "disabled" }
                ))
            }
            Self::Confirm(tx)
                if value.get("transaction") == Some(&json!(tx))
                    && value.get("confirmed").and_then(Value::as_bool) == Some(true) =>
            {
                Ok(format!("Confirmed trial {tx}."))
            }
            _ => Err("The daemon returned an unexpected profile response.".into()),
        }
    }
}

fn boot_status(ui: &mut Ui, store: &Store, key: &DraftKey, available: bool) -> Option<Change> {
    ui.strong("Startup and recovery");
    let Some(g) = gate(store, key) else {
        ui.weak("Waiting for boot-guard status.");
        return None;
    };
    ui.label(format!(
        "Startup slot · {}",
        g.startup_profile.as_deref().unwrap_or("None")
    ));
    ui.horizontal_wrapped(|ui| {
        ui.label(if g.maintenance {
            "Maintenance enabled"
        } else {
            "Maintenance off"
        });
        ui.strong(if g.inhibited {
            "Startup replay inhibited"
        } else if g.startup_profile.is_none() {
            "No startup slot selected"
        } else {
            "Startup replay permitted"
        });
    });
    let pending = trial_outstanding(store, key, g);
    if pending {
        let tx = g
            .pending_transaction
            .as_deref()
            .or_else(|| {
                store
                    .watchdog
                    .as_ref()
                    .filter(|w| w.device == key.bdf)?
                    .transaction
                    .as_deref()
            })
            .or_else(|| {
                store
                    .status
                    .as_ref()
                    .filter(|s| DraftKey::from(&s.identity) == *key)?
                    .pending_transaction
                    .as_deref()
            });
        ui.label(format!(
            "Pending transaction · {}",
            tx.unwrap_or("unavailable")
        ));
        ui.weak("New trials and startup changes wait until the pending transaction finishes.");
    } else {
        ui.weak("No pending transaction. Startup replay requires a confirmed slot revision.");
    }
    let mut change = None;
    ui.horizontal_wrapped(|ui| {
        if let Some(tx) = confirmable(store, key, g) {
            if ui
                .add_enabled(available, egui::Button::new("Confirm trial"))
                .clicked()
            {
                change = Some(Change::Confirm(tx.into()));
            }
        }
        if ui
            .add_enabled(
                available && !pending && !g.maintenance && g.startup_profile.is_some(),
                egui::Button::new("Clear startup slot"),
            )
            .clicked()
        {
            change = Some(Change::Startup(None));
        }
        let button = if g.maintenance {
            "Leave maintenance"
        } else {
            "Enter maintenance"
        };
        if ui
            .add_enabled(available && !pending, egui::Button::new(button))
            .clicked()
        {
            change = Some(Change::Maintenance(!g.maintenance));
        }
    });
    change
}

fn setting_label(s: &Setting) -> String {
    match s {
        Setting::PowerLimit { mw } => format!("Power limit · {:.3} W", f64::from(*mw) / 1000.0),
        Setting::TemperatureLimit { c } => format!("Temperature limit · {c} °C"),
        Setting::ClockOffset {
            domain,
            pstate,
            mhz,
        } => {
            let scope = if *pstate == isg_protocol::automatic_clock_pstate() {
                "automatic scope".into()
            } else if *pstate == u32::MAX {
                "legacy scope".into()
            } else {
                format!("P{pstate}")
            };
            format!("{domain:?} clock offset · {mhz:+} MHz ({scope})")
        }
        Setting::LockedClocks { range: Some(r) } => {
            format!("Clock range · {}–{} MHz", r.min_mhz, r.max_mhz)
        }
        Setting::LockedClocks { range: None } => "Clock range · driver default".into(),
        Setting::Fan {
            index,
            percent: Some(v),
        } => format!("Fan {index} · {v}%"),
        Setting::Fan {
            index,
            percent: None,
        } => format!("Fan {index} · automatic"),
    }
}

impl Profiles {
    fn synchronize(&mut self, store: &mut Store, key: &DraftKey) {
        if self.scope != Some(store.selection_epoch()) {
            self.scope = Some(store.selection_epoch());
            self.saved.clear();
            self.list_loaded = false;
            self.refresh = true;
            self.list_error = None;
            self.change = None;
            self.overwrite = None;
            self.message.clear();
        }
        if let Some(value) = store.take_reply(LIST) {
            let result = match value.pointer("/error/message").and_then(Value::as_str) {
                Some(error) => Err(error.to_owned()),
                None => serde_json::from_value::<Vec<Profile>>(value).map_err(|e| e.to_string()),
            };
            self.saved.clear();
            self.list_loaded = result.is_ok();
            self.list_error = None;
            match result {
                Ok(list) => {
                    for p in list {
                        if let Err(e) = check_profile(&p, key) {
                            self.list_error = Some(e);
                        } else {
                            self.saved.insert(p.name.clone(), p);
                        }
                    }
                    let slots = self.drafts.entry(key.clone()).or_default();
                    if slots.name.is_empty() {
                        if let Some(first) = self.saved.keys().next() {
                            slots.name = first.clone();
                        }
                    }
                }
                Err(error) => self.list_error = Some(error),
            }
        }
        if let Some(value) = store.take_reply(CHANGE) {
            if let Some(change) = self.change.take() {
                let saved = matches!(change, Change::Save(_));
                let slots = self.drafts.entry(key.clone()).or_default();
                let result = change.accept(value, key, slots);
                if result.is_ok() && saved {
                    self.saved.clear();
                    self.list_loaded = false;
                    self.refresh = true;
                }
                self.message = result.unwrap_or_else(|e| e);
            }
        }
        if self.refresh
            && store.request(
                LIST,
                "profile",
                json!(ProfileRequest::List {
                    device: key.bdf.clone()
                }),
                false,
            )
        {
            self.refresh = false;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, store: &mut Store) {
        egui::ScrollArea::vertical()
            .id_salt("profiles.scroll")
            .show(ui, |ui| self.slots(ui, store));
    }

    fn slots(&mut self, ui: &mut Ui, store: &mut Store) {
        ui.heading("Profile slots");
        let Some(key) = store.draft_key().filter(|_| store.connected) else {
            ui.label("Connect and select a GPU to open its bound slots.");
            return;
        };
        self.synchronize(store, &key);
        ui.monospace(format!("{}   {}", key.bdf, key.uuid));
        let slots = self.drafts.entry(key.clone()).or_default();
        let available = store.can_write() && !store.pending(CHANGE);
        let idle =
            gate(store, &key).is_some_and(|g| !g.maintenance && !trial_outstanding(store, &key, g));
        ui.horizontal_wrapped(|ui| {
            ui.strong("Device slots");
            if ui
                .add_enabled(!store.pending(LIST), egui::Button::new("Refresh slots"))
                .clicked()
            {
                self.refresh = true;
            }
            if store.pending(LIST) {
                ui.spinner();
            }
        });
        if let Some(error) = &self.list_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let names: BTreeSet<_> = self.saved.keys().chain(slots.staged.keys()).collect();
        if self.list_loaded && names.is_empty() {
            ui.weak(
                "No saved slots. Import a profile or name a slot and capture the current settings.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            for name in names {
                let label = if slots.staged.contains_key(name) {
                    format!("{name} · draft")
                } else {
                    name.clone()
                };
                if ui.selectable_label(&slots.name == name, label).clicked() {
                    slots.name = name.clone();
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Slot name");
            ui.text_edit_singleline(&mut slots.name);
            let current = store.status.as_ref().filter(|s| DraftKey::from(&s.identity) == key && !s.settings.is_empty());
            let capture = ui.add_enabled(
                valid_name(&slots.name) && current.is_some(),
                egui::Button::new("Capture current settings"),
            );
            if capture.clicked() {
                if let Some(s) = current {
                    let p = Profile {
                        version: 2,
                        name: slots.name.clone(),
                        bdf: key.bdf.clone(),
                        uuid: key.uuid.clone(),
                        settings: s.settings.clone(),
                    };
                    match check_profile(&p, &key) {
                        Ok(()) => {
                            slots.staged.insert(p.name.clone(), p);
                            self.message = "Current readbacks staged. Save the slot to keep this revision on the daemon.".into();
                        }
                        Err(error) => self.message = error,
                    }
                }
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("JSON file");
            ui.add(egui::TextEdit::singleline(&mut slots.file).hint_text("Profile file path"));
            if ui
                .add_enabled(!slots.file.is_empty(), egui::Button::new("Import draft"))
                .clicked()
            {
                match read_profile(Path::new(&slots.file), &key) {
                    Ok(p) => {
                        slots.name = p.name.clone();
                        self.message = format!(
                            "Imported {} as a local draft. Save slot writes it to the daemon.",
                            p.name
                        );
                        slots.staged.insert(p.name.clone(), p);
                    }
                    Err(error) => self.message = format!("Import failed. {error}"),
                }
            }
        });
        let draft = slots.staged.get(&slots.name);
        let stored = self.saved.get(&slots.name);
        let shown = draft.or(stored);
        let mut change = None;
        if let Some(p) = shown {
            ui.strong(format!(
                "{} · {}",
                p.name,
                if draft.is_some() {
                    "Unsaved draft"
                } else {
                    "Saved on daemon"
                }
            ));
            for s in &p.settings {
                ui.label(setting_label(s));
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !slots.file.is_empty(),
                        egui::Button::new("Export displayed slot"),
                    )
                    .clicked()
                {
                    self.overwrite = None;
                    match export_profile(Path::new(&slots.file), p, false) {
                        Ok(()) => self.message = format!("Exported {} to {}.", p.name, slots.file),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            self.overwrite = Some((slots.file.clone(), p.clone()));
                            self.message = "The export destination already exists.".into();
                        }
                        Err(e) => self.message = format!("Export failed. {e}"),
                    }
                }
                if self
                    .overwrite
                    .as_ref()
                    .is_some_and(|(path, profile)| path == &slots.file && profile == p)
                    && ui.button("Replace existing file").clicked()
                {
                    self.message = match export_profile(Path::new(&slots.file), p, true) {
                        Ok(()) => format!("Replaced {} with slot {}.", slots.file, p.name),
                        Err(e) => format!("Export failed. {e}"),
                    };
                    self.overwrite = None;
                }
            });
            if draft.is_some() && stored.is_some() {
                ui.weak("Saving this draft replaces the saved slot revision.");
            }
            let mutate = available && idle && self.list_loaded;
            let discard = ui
                .horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(mutate && draft.is_some(), egui::Button::new("Save slot"))
                        .clicked()
                    {
                        change = Some(Change::Save(p.clone()));
                    }
                    if ui
                        .add_enabled(
                            mutate && draft.is_none(),
                            egui::Button::new("Try saved slot"),
                        )
                        .clicked()
                    {
                        change = Some(Change::Try(p.clone(), transaction_id("profile")));
                    }
                    let already_startup =
                        gate(store, &key).and_then(|g| g.startup_profile.as_ref()) == Some(&p.name);
                    if ui
                        .add_enabled(
                            mutate && draft.is_none() && !already_startup,
                            egui::Button::new("Use at startup"),
                        )
                        .clicked()
                    {
                        change = Some(Change::Startup(Some(p.clone())));
                    }
                    draft.is_some() && ui.button("Discard draft").clicked()
                })
                .inner;
            if discard {
                slots.staged.remove(&slots.name);
                self.message = "Local slot draft discarded.".into();
            }
        }
        store.set_dirty("profiles", !slots.staged.is_empty());
        ui.separator();
        if let Some(action) = boot_status(ui, store, &key, available) {
            change = Some(action);
        }
        if let Some(action) = change {
            if action.send(store, &key, &self.saved) {
                self.change = Some(action);
                self.message.clear();
            } else {
                self.message =
                    "Request was not queued. Check the current device and session status.".into();
            }
        }
        if store.pending(CHANGE) {
            ui.label("Waiting for the daemon…");
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::{DeviceCaps, DeviceIdentity, EffectiveRole, WhoAmI};
    use std::time::Instant;

    fn fixture() -> (Store, DraftKey, Profile) {
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: true,
                effective_role: EffectiveRole::Administrator,
                sim_mode: true,
            }),
        );
        let identity = DeviceIdentity {
            bdf: "0000:01:00.0".parse().unwrap(),
            uuid: "GPU-test".into(),
            name: "Test GPU".into(),
            generation: 3,
        };
        let key = DraftKey::from(&identity);
        store.devices.push(DeviceCaps {
            identity,
            driver: "test".into(),
            offsets: vec![],
            power: None,
            locked_clocks: None,
            fans: vec![],
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities: BTreeMap::new(),
        });
        store.select(&key.bdf);
        store.bootguard = Some(BootGuardStatus {
            device: key.bdf.clone(),
            startup_profile: None,
            maintenance: false,
            pending_transaction: None,
            inhibited: false,
        });
        let p = Profile {
            version: 2,
            name: "quiet".into(),
            bdf: key.bdf.clone(),
            uuid: key.uuid.clone(),
            settings: vec![Setting::PowerLimit { mw: 190_000 }],
        };
        (store, key, p)
    }

    #[test]
    fn json_import_export_is_bound_and_replace_preserves_the_original_until_chosen() {
        let (_, key, mut p) = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slot.json");
        export_profile(&path, &p, false).unwrap();
        assert_eq!(read_profile(&path, &key).unwrap(), p);
        let original = fs::read(&path).unwrap();
        p.settings[0] = Setting::PowerLimit { mw: 200_000 };
        assert_eq!(
            export_profile(&path, &p, false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        export_profile(&path, &p, true).unwrap();
        assert_eq!(read_profile(&path, &key).unwrap(), p);
        let mut replaced = key.clone();
        replaced.uuid.push('2');
        assert!(read_profile(&path, &replaced).is_err());
        replaced = key.clone();
        replaced.bdf = "0000:02:00.0".parse().unwrap();
        assert!(read_profile(&path, &replaced).is_err());
        let mut wrong = json!(p);
        wrong["settings"] =
            json!([{"kind":"locked_clocks","range":{"min_mhz":500,"max_mhz":1000,"typo":42}}]);
        fs::write(&path, wrong.to_string()).unwrap();
        assert!(read_profile(&path, &key).unwrap_err().contains("typo"));
        fs::write(&path, br#"{"version":2,"version":1}"#).unwrap();
        assert!(read_profile(&path, &key).unwrap_err().contains("duplicate"));
        fs::write(&path, vec![b' '; MAX_FRAME + 1]).unwrap();
        assert!(read_profile(&path, &key).unwrap_err().contains("limit"));
    }

    #[test]
    fn explicit_save_keeps_a_newer_draft_and_distinct_named_slots() {
        let (mut store, key, p) = fixture();
        let mut slots = Slots::default();
        slots.staged.insert(p.name.clone(), p.clone());
        let mut other = p.clone();
        other.name = "performance".into();
        slots.staged.insert(other.name.clone(), other.clone());
        assert!(!store.pending(CHANGE));
        let action = Change::Save(p.clone());
        assert!(action.send(&mut store, &key, &BTreeMap::new()));
        let queued = store.next_call(Instant::now()).unwrap();
        assert_eq!(queued.call.method, "profile");
        assert_eq!(queued.call.params, json!({"op": "save", "profile": p}));
        let mut newer = p.clone();
        newer.settings = vec![Setting::TemperatureLimit { c: 80 }];
        slots.staged.insert(newer.name.clone(), newer.clone());
        action.accept(json!(p), &key, &mut slots).unwrap();
        assert_eq!(slots.staged.get(&p.name), Some(&newer));
        Change::Save(newer.clone())
            .accept(json!(newer), &key, &mut slots)
            .unwrap();
        assert_eq!(slots.staged.values().collect::<Vec<_>>(), [&other]);
    }

    #[test]
    fn startup_and_trials_require_the_saved_bound_slot_and_an_idle_device() {
        let (mut store, key, p) = fixture();
        let saved = BTreeMap::from([(p.name.clone(), p.clone())]);
        let mut alien = p.clone();
        alien.uuid.push('2');
        assert!(!Change::Startup(Some(alien.clone())).send(&mut store, &key, &saved));
        assert!(!Change::Save(alien).send(&mut store, &key, &saved));
        let mut changed = p.clone();
        changed.settings.clear();
        assert!(!Change::Try(changed, "trial".into()).send(&mut store, &key, &saved));
        store.bootguard.as_mut().unwrap().pending_transaction = Some("earlier-trial".into());
        assert!(!Change::Try(p.clone(), "trial".into()).send(&mut store, &key, &saved));
        assert!(!Change::Startup(Some(p.clone())).send(&mut store, &key, &saved));
        assert!(!Change::Confirm("wrong-trial".into()).send(&mut store, &key, &saved));
        store.bootguard.as_mut().unwrap().pending_transaction = None;
        store.bootguard.as_mut().unwrap().maintenance = true;
        assert!(!Change::Startup(Some(p.clone())).send(&mut store, &key, &saved));
        store.bootguard.as_mut().unwrap().maintenance = false;
        let mut old = key.clone();
        old.generation -= 1;
        assert!(!Change::Save(p.clone()).send(&mut store, &old, &saved));
        assert!(Change::Startup(Some(p.clone())).send(&mut store, &key, &saved));
        let queued = store.next_call(Instant::now()).unwrap();
        assert_eq!(
            queued.call.params,
            json!({"op":"set_startup","device":key.bdf,"name":p.name})
        );
    }

    #[test]
    fn reconnect_requires_a_new_slot_list_but_keeps_only_matching_device_drafts() {
        let (mut store, key, p) = fixture();
        let mut view = Profiles::default();
        view.synchronize(&mut store, &key);
        let list = store.next_call(Instant::now()).unwrap();
        store.complete(list, Ok(json!([p])), Instant::now());
        view.synchronize(&mut store, &key);
        assert!(view.list_loaded && view.saved.contains_key(&p.name));
        view.drafts
            .get_mut(&key)
            .unwrap()
            .staged
            .insert(p.name.clone(), p.clone());
        let peer = store.identity.clone().unwrap();
        let mut device = store.devices[0].clone();
        store.offline(1, "disconnected".into());
        store.online(2, Ok(peer));
        device.identity.generation += 1;
        store.devices.push(device);
        store.select(&key.bdf);
        let next = store.draft_key().unwrap();
        view.synchronize(&mut store, &next);
        assert!(view.saved.is_empty() && !view.list_loaded && store.pending(LIST));
        assert!(view.drafts.get(&next).is_none_or(|s| s.staged.is_empty()));
        assert!(!store.dirty("profiles"));
    }

    #[test]
    fn visible_import_stages_the_embedded_slot_until_save_is_clicked() {
        use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};
        let (mut store, key, p) = fixture();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("incoming.json");
        export_profile(&file, &p, false).unwrap();
        let mut view = Profiles::default();
        view.synchronize(&mut store, &key);
        let list = store.next_call(Instant::now()).unwrap();
        store.complete(list, Ok(json!([])), Instant::now());
        view.synchronize(&mut store, &key);
        view.drafts.get_mut(&key).unwrap().file = file.to_string_lossy().into_owned();

        let ctx = egui::Context::default();
        let draw = |view: &mut Profiles, store: &mut Store, events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 900.0))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| view.show(ui, store));
            })
        };
        let click = |label, view: &mut Profiles, store: &mut Store| {
            let frame = draw(view, store, vec![]);
            let pos = frame
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap();
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            draw(view, store, vec![Event::PointerMoved(pos), button(true)]);
            draw(view, store, vec![button(false)]);
        };
        draw(&mut view, &mut store, vec![]);
        click("Import draft", &mut view, &mut store);
        assert_eq!(view.drafts[&key].staged.get(&p.name), Some(&p));
        assert!(store.dirty("profiles") && !store.pending(CHANGE));
        click("Save slot", &mut view, &mut store);
        assert!(store.pending(CHANGE));
        let request = store.next_call(Instant::now()).unwrap();
        assert_eq!(request.call.params, json!({"op": "save", "profile": p}));
    }
}
