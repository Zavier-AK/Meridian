//! App-wide preferences from the Settings tab, kept as JSON in the app's data folder.
//!
//! Per-project choices (the fleet, its tools) stay in each project's `roles.toml`; this
//! holds only what applies to the app as a whole.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "settings.json";
/// The OpenRouter key, kept apart from the settings so it never travels with them.
const OPENROUTER_KEY_FILE: &str = "openrouter.key";
/// How many OpenRouter models the fleet editor offers; its catalog runs to hundreds.
const MAX_OPENROUTER_MODELS: usize = 40;

/// The type pairings the app bundles (see `fonts.ts`). The first is the default.
pub const FONTS: &[&str] = &["grotesk", "geist", "plex", "editorial", "manrope", "system"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The head agent's model when a project is opened without choosing one. `None` is
    /// the latest Sonnet (`harness_core::orchestrator::HEAD_MODEL`).
    pub default_model: Option<String>,
    /// The head agent's turn limit — the runaway-loop rail for a whole conversation.
    pub max_turns: u32,
    /// Notify when a worker finishes or a merge waits, while the window is in the back.
    pub notifications: bool,
    /// The theme's three colours, each `#rrggbb`; `None` keeps the theme's own. The
    /// base is the background everything is tinted from, the accent is buttons,
    /// selection and links, and the second accent is pull requests, the background glow
    /// and the gradients.
    pub base: Option<String>,
    pub accent: Option<String>,
    pub accent_2: Option<String>,
    /// The type pairing, one of [`FONTS`].
    pub font: String,
    /// Push-to-talk.
    pub voice: crate::voice::VoiceSettings,
    /// OpenRouter models offered when a role is reassigned, e.g. `qwen/qwen3-coder`.
    pub openrouter_models: Vec<String>,
    /// What agents learn, kept between projects.
    pub notes: NotesSettings,
    /// The folder Meridian opens at launch, for chats that aren't about a project yet.
    /// `None` is `~/Documents/Meridian Home`.
    pub home_folder: Option<String>,
    /// The moving ASCII layer behind the window.
    pub background: BackgroundSettings,
    /// Sorting each message before the head agent sees it.
    pub router: RouterSettings,
}

/// The router: plain rules first, then the newest Haiku for what they can't settle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RouterSettings {
    /// Route messages at all. Off, every message goes to the head agent untouched.
    pub enabled: bool,
    /// Ask Haiku when the rules can't tell. Off, only the rules route.
    pub use_model: bool,
    /// Send a quick question to the side chat instead of the head agent.
    pub questions_to_side_chat: bool,
}

impl Default for RouterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            use_model: true,
            questions_to_side_chat: true,
        }
    }
}

/// The ASCII background's styles, as `asciiEngine.ts` draws them; "off" draws none.
pub const BACKGROUND_STYLES: &[&str] = &[
    "off", "liquid", "tide", "current", "ripple", "leaves", "sakura",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackgroundSettings {
    /// One of [`BACKGROUND_STYLES`].
    pub style: String,
    /// How strongly it shows, 0.1 to 1.
    pub intensity: f64,
    /// 0 (still) to 2.
    pub speed: f64,
    /// Character cell height in pixels, 8 to 18: smaller is finer.
    pub grain: u32,
    /// Its own two colours, `#rrggbb`; `None` follows the theme's accents.
    pub accent: Option<String>,
    pub accent_2: Option<String>,
    /// Fade it out across the middle of the window, so it frames what you read
    /// rather than sitting behind it.
    pub clear_middle: bool,
}

impl Default for BackgroundSettings {
    fn default() -> Self {
        Self {
            style: "liquid".into(),
            intensity: 0.6,
            speed: 1.0,
            grain: 12,
            accent: None,
            accent_2: None,
            clear_middle: true,
        }
    }
}

/// A `#rrggbb` colour, lower-cased; blank is `None`.
fn hex_colour(colour: Option<String>) -> Result<Option<String>, String> {
    let colour = colour
        .map(|c| c.trim().to_lowercase())
        .filter(|c| !c.is_empty());
    if let Some(c) = &colour {
        // Interpolated into CSS, so nothing but the six hex digits gets through.
        let valid =
            c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|c| c.is_ascii_hexdigit());
        if !valid {
            return Err(format!("`{c}` is not a #rrggbb colour"));
        }
    }
    Ok(colour)
}

impl BackgroundSettings {
    pub fn validated(mut self) -> Result<Self, String> {
        self.style = self.style.trim().to_lowercase();
        if !BACKGROUND_STYLES.contains(&self.style.as_str()) {
            return Err(format!(
                "`{}` isn't a background: {}",
                self.style,
                BACKGROUND_STYLES.join(", ")
            ));
        }
        if !(0.1..=1.0).contains(&self.intensity) {
            return Err("background intensity must be between 0.1 and 1".into());
        }
        if !(0.0..=2.0).contains(&self.speed) {
            return Err("background speed must be between 0 and 2".into());
        }
        if !(8..=18).contains(&self.grain) {
            return Err("background grain must be between 8 and 18 pixels".into());
        }
        self.accent = hex_colour(self.accent.take())?;
        self.accent_2 = hex_colour(self.accent_2.take())?;
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotesSettings {
    pub enabled: bool,
    /// The folder; `None` is `~/Documents/Meridian Notes`.
    pub folder: Option<String>,
}

impl Default for NotesSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            folder: None,
        }
    }
}

impl NotesSettings {
    /// The notes, when on.
    pub fn notes(&self) -> Option<harness_core::notes::Notes> {
        if !self.enabled {
            return None;
        }
        let root = match &self.folder {
            Some(folder) => PathBuf::from(folder),
            None => harness_core::notes::Notes::default_root()?,
        };
        Some(harness_core::notes::Notes::new(root))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_model: None,
            max_turns: 200,
            notifications: true,
            base: None,
            accent: None,
            accent_2: None,
            font: FONTS[0].to_string(),
            voice: crate::voice::VoiceSettings::default(),
            openrouter_models: Vec::new(),
            notes: NotesSettings::default(),
            home_folder: None,
            background: BackgroundSettings::default(),
            router: RouterSettings::default(),
        }
    }
}

/// `~/…` spelled out, so a folder typed the short way still works.
fn expand_home(folder: String) -> String {
    match (folder.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{}/{rest}", home.trim_end_matches('/')),
        _ => folder,
    }
}

impl Settings {
    /// The home folder: the one set, or `~/Documents/Meridian Home`.
    pub fn home_folder(&self) -> Option<PathBuf> {
        match &self.home_folder {
            Some(folder) => Some(PathBuf::from(folder)),
            None => {
                let home = std::env::var_os("HOME").map(PathBuf::from)?;
                Some(home.join("Documents").join("Meridian Home"))
            }
        }
    }
}

impl Settings {
    /// Normalize, and refuse what would break a session rather than store it.
    pub fn validated(mut self) -> Result<Self, String> {
        self.default_model = self
            .default_model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty());
        if let Some(model) = &self.default_model {
            // Never starting with `-`: it is passed as the value of `--model`, and must not
            // be mistaken for a flag of its own.
            let valid = model.len() <= 100
                && !model.starts_with('-')
                && model.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '[' | ']' | '/')
                });
            if !valid {
                return Err(format!("`{model}` does not look like a model name"));
            }
        }
        if !(1..=1000).contains(&self.max_turns) {
            return Err("max turns must be between 1 and 1000".into());
        }
        for colour in [&mut self.base, &mut self.accent, &mut self.accent_2] {
            *colour = hex_colour(colour.take())?;
        }
        self.background = self.background.validated()?;
        self.font = self.font.trim().to_lowercase();
        if !FONTS.contains(&self.font.as_str()) {
            return Err(format!(
                "`{}` isn't one of the fonts: {}",
                self.font,
                FONTS.join(", ")
            ));
        }
        self.voice = self.voice.validated()?;
        let mut models: Vec<String> = Vec::new();
        for model in self.openrouter_models.iter().map(|m| m.trim()) {
            if model.is_empty() || models.iter().any(|m| m == model) {
                continue;
            }
            if !harness_core::openrouter::valid_slug(model) {
                return Err(format!(
                    "`{model}` isn't an OpenRouter model id — they look like vendor/model"
                ));
            }
            models.push(model.to_string());
        }
        if models.len() > MAX_OPENROUTER_MODELS {
            return Err(format!(
                "at most {MAX_OPENROUTER_MODELS} OpenRouter models can be offered"
            ));
        }
        self.openrouter_models = models;
        self.notes.folder = self
            .notes
            .folder
            .take()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .map(expand_home);
        if let Some(folder) = &self.notes.folder {
            if !Path::new(folder).is_absolute() {
                return Err(format!("the notes folder `{folder}` must be a full path"));
            }
        }
        self.home_folder = self
            .home_folder
            .take()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .map(expand_home);
        if let Some(folder) = &self.home_folder {
            if !Path::new(folder).is_absolute() {
                return Err(format!("the home folder `{folder}` must be a full path"));
            }
        }
        Ok(self)
    }
}

pub fn path() -> Option<PathBuf> {
    Some(harness_core::extensions::app_data_dir()?.join(FILE))
}

impl Settings {
    /// Valid settings, keeping every part that is valid and putting back the default for
    /// each part that isn't.
    ///
    /// Loading used to throw the whole file away over one bad value: a font or a
    /// background style a later version dropped, a colour edited by hand. Everything went
    /// back to defaults, the home folder included, so the next launch opened a different
    /// home with none of its chats, and the next save wrote the defaults over the file.
    pub fn repaired(self) -> Settings {
        if let Ok(valid) = self.clone().validated() {
            return valid;
        }
        let d = Settings::default();
        // Each part on its own over the defaults, which are valid: any failure is that
        // part's.
        let ok = |part: Settings| part.validated().is_ok();
        let mut out = d.clone();
        macro_rules! keep {
            ($($field:ident),*) => {$(
                if ok(Settings { $field: self.$field.clone(), ..d.clone() }) {
                    out.$field = self.$field.clone();
                } else {
                    tracing::warn!(concat!("settings: `", stringify!($field), "` was not valid; using the default"));
                }
            )*};
        }
        keep!(
            default_model,
            max_turns,
            notifications,
            base,
            accent,
            accent_2,
            font,
            voice,
            openrouter_models,
            notes,
            home_folder,
            background,
            router
        );
        out.validated().unwrap_or_default()
    }
}

/// From a settings object with a value of the wrong type in it (`"max_turns": "lots"`),
/// the fields that do read. `None` when it isn't a JSON object at all.
fn keep_readable_fields(text: &str) -> Option<Settings> {
    let serde_json::Value::Object(fields) = serde_json::from_str(text).ok()? else {
        return None;
    };
    let readable: serde_json::Map<String, serde_json::Value> = fields
        .into_iter()
        .filter(|(name, value)| {
            let one = serde_json::Map::from_iter([(name.clone(), value.clone())]);
            let reads = serde_json::from_value::<Settings>(one.into()).is_ok();
            if !reads {
                tracing::warn!("settings: `{name}` could not be read; using the default");
            }
            reads
        })
        .collect();
    serde_json::from_value(readable.into()).ok()
}

/// A missing or unreadable file means defaults: settings are never a reason not to start.
/// A file with some bad values keeps the rest ([`Settings::repaired`]).
pub fn load_from(path: &Path) -> Settings {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Settings::default();
    };
    match serde_json::from_str::<Settings>(&text).or_else(|e| keep_readable_fields(&text).ok_or(e))
    {
        Ok(settings) => settings.repaired(),
        Err(_) => {
            // Not JSON, or a value of the wrong type: kept aside rather than overwritten
            // by the next save, so a hand edit gone wrong can be put right.
            crate::atomic::set_aside(path);
            Settings::default()
        }
    }
}

pub fn load() -> Settings {
    path().map(|path| load_from(&path)).unwrap_or_default()
}

pub fn save_to(path: &Path, settings: &Settings) -> Result<(), String> {
    crate::atomic::write_json(path, settings)
}

fn openrouter_key_path() -> Option<PathBuf> {
    Some(harness_core::extensions::app_data_dir()?.join(OPENROUTER_KEY_FILE))
}

pub fn load_openrouter_key() -> Option<String> {
    openrouter_key_path().and_then(|path| load_key_from(&path))
}

pub fn save_openrouter_key(key: Option<&str>) -> Result<(), String> {
    let path = openrouter_key_path().ok_or("no home directory to keep the key in")?;
    save_key_to(&path, key)
}

fn load_key_from(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|key| !key.is_empty())
}

/// Readable by this user alone. `None` removes it.
fn save_key_to(path: &Path, key: Option<&str>) -> Result<(), String> {
    let Some(key) = key else {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    };
    let key = key.trim();
    let plausible =
        !key.is_empty() && key.len() <= 300 && key.chars().all(|c| c.is_ascii_graphic());
    if !plausible {
        return Err("that doesn't look like an API key".into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("key.{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    {
        use std::io::Write;
        let mut file = options.open(&tmp).map_err(|e| e.to_string())?;
        file.write_all(key.as_bytes()).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_broken_file_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_from(&dir.path().join("none.json")),
            Settings::default()
        );
        std::fs::write(dir.path().join("bad.json"), "{ not json").unwrap();
        assert_eq!(load_from(&dir.path().join("bad.json")), Settings::default());
    }

    /// One bad value costs that value, not the whole file: above all not the home
    /// folder, which decides which chats the next launch opens.
    #[test]
    fn one_bad_value_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // A font a later version dropped, and a colour edited by hand.
        std::fs::write(
            &path,
            r##"{"home_folder": "/Users/me/Elsewhere", "font": "comic-sans",
                "accent": "red", "max_turns": 77,
                "router": {"enabled": true, "use_model": false, "questions_to_side_chat": false}}"##,
        )
        .unwrap();
        let s = load_from(&path);
        assert_eq!(s.home_folder.as_deref(), Some("/Users/me/Elsewhere"));
        assert_eq!(s.max_turns, 77);
        assert!(!s.router.use_model && !s.router.questions_to_side_chat);
        assert_eq!(s.font, Settings::default().font);
        assert_eq!(s.accent, None);
        assert!(s.clone().validated().is_ok());

        // A value of the wrong type: the same.
        std::fs::write(
            &path,
            r#"{"home_folder": "/Users/me/Elsewhere", "max_turns": "lots", "notifications": false}"#,
        )
        .unwrap();
        let s = load_from(&path);
        assert_eq!(s.home_folder.as_deref(), Some("/Users/me/Elsewhere"));
        assert_eq!(s.max_turns, Settings::default().max_turns);
        assert!(!s.notifications);
    }

    #[test]
    fn a_file_that_is_not_settings_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ half a file").unwrap();
        assert_eq!(load_from(&path), Settings::default());
        assert!(!path.exists());
        let aside = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("settings.json.unreadable-"));
        assert!(aside.is_some());
        // An empty file (a write cut short) reads as defaults too.
        std::fs::write(&path, "").unwrap();
        assert_eq!(load_from(&path), Settings::default());
    }

    #[test]
    fn settings_round_trip_and_fill_in_missing_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let settings = Settings {
            default_model: Some("opus".into()),
            max_turns: 80,
            notifications: false,
            base: Some("#0c0c0e".into()),
            accent: Some("#e0567a".into()),
            accent_2: Some("#ffc43d".into()),
            font: "plex".into(),
            voice: crate::voice::VoiceSettings {
                enabled: true,
                confidence: 0.8,
                ..Default::default()
            },
            openrouter_models: vec!["qwen/qwen3-coder".into()],
            notes: NotesSettings {
                enabled: false,
                folder: Some("/Users/me/Vault".into()),
            },
            home_folder: Some("/Users/me/Meridian Home".into()),
            router: RouterSettings {
                enabled: true,
                use_model: false,
                questions_to_side_chat: false,
            },
            background: BackgroundSettings {
                style: "sakura".into(),
                intensity: 0.4,
                speed: 0.5,
                grain: 10,
                accent: Some("#ff7ac6".into()),
                accent_2: None,
                clear_middle: false,
            },
        };
        save_to(&path, &settings).unwrap();
        assert_eq!(load_from(&path), settings);

        // A file from an older version, missing newer fields, still loads.
        std::fs::write(&path, r#"{"max_turns": 50}"#).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.max_turns, 50);
        assert!(loaded.notifications);
        assert_eq!(loaded.background, BackgroundSettings::default());
    }

    #[test]
    fn the_background_takes_only_what_it_can_draw() {
        let with = |background: BackgroundSettings| {
            Settings {
                background,
                ..Default::default()
            }
            .validated()
        };
        let ok = with(BackgroundSettings {
            style: " Leaves ".into(),
            accent: Some(" #7BE38A ".into()),
            accent_2: Some("".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(ok.background.style, "leaves");
        assert_eq!(ok.background.accent.as_deref(), Some("#7be38a"));
        assert_eq!(ok.background.accent_2, None);

        for bad in [
            BackgroundSettings {
                style: "fireworks".into(),
                ..Default::default()
            },
            BackgroundSettings {
                intensity: 0.0,
                ..Default::default()
            },
            BackgroundSettings {
                speed: 3.0,
                ..Default::default()
            },
            BackgroundSettings {
                grain: 40,
                ..Default::default()
            },
            BackgroundSettings {
                accent: Some("url(x)".into()),
                ..Default::default()
            },
        ] {
            assert!(with(bad.clone()).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn values_that_would_break_a_session_are_refused() {
        let bad = [
            Settings {
                max_turns: 0,
                ..Default::default()
            },
            Settings {
                max_turns: 5000,
                ..Default::default()
            },
            Settings {
                accent: Some("red".into()),
                ..Default::default()
            },
            Settings {
                font: "comic-sans".into(),
                ..Default::default()
            },
            Settings {
                default_model: Some("--dangerously-skip".into()),
                ..Default::default()
            },
            Settings {
                default_model: Some("has space".into()),
                ..Default::default()
            },
            Settings {
                openrouter_models: vec!["--model".into()],
                ..Default::default()
            },
            Settings {
                openrouter_models: vec!["no-vendor".into()],
                ..Default::default()
            },
            Settings {
                base: Some("#12345".into()),
                ..Default::default()
            },
            Settings {
                accent_2: Some("#1234567); x".into()),
                ..Default::default()
            },
            Settings {
                notes: NotesSettings {
                    enabled: true,
                    folder: Some("relative/notes".into()),
                },
                ..Default::default()
            },
        ];
        for settings in bad {
            assert!(settings.clone().validated().is_err(), "{settings:?}");
        }
        let blank = Settings {
            default_model: Some("  ".into()),
            ..Default::default()
        };
        assert_eq!(blank.validated().unwrap().default_model, None);
        let tilde = Settings {
            notes: NotesSettings {
                enabled: true,
                folder: Some("~/Notes".into()),
            },
            ..Default::default()
        };
        let folder = tilde.validated().unwrap().notes.folder.unwrap();
        assert!(
            Path::new(&folder).is_absolute() && folder.ends_with("/Notes"),
            "{folder}"
        );

        let models = Settings {
            openrouter_models: vec![
                " qwen/qwen3-coder ".into(),
                "qwen/qwen3-coder".into(),
                "".into(),
            ],
            ..Default::default()
        };
        assert_eq!(
            models.validated().unwrap().openrouter_models,
            ["qwen/qwen3-coder"]
        );
    }

    #[test]
    fn the_openrouter_key_is_kept_private_and_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OPENROUTER_KEY_FILE);
        assert_eq!(load_key_from(&path), None);

        save_key_to(&path, Some("  sk-or-v1-abc \n")).unwrap();
        assert_eq!(load_key_from(&path).as_deref(), Some("sk-or-v1-abc"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        assert!(save_key_to(&path, Some("has space")).is_err());
        assert!(save_key_to(&path, Some("")).is_err());

        save_key_to(&path, None).unwrap();
        assert_eq!(load_key_from(&path), None);
        // Removing what isn't there is fine.
        save_key_to(&path, None).unwrap();
    }
}
