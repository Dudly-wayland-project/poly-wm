//! Icon theme lookup and desktop settings, used only by the raster helper.
//!
//! Lookup follows the freedesktop icon theme directory/size/inheritance rules.
//! No GTK runtime or compositor state crosses the helper's thread boundary.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

type Ini = HashMap<String, HashMap<String, String>>;

fn ini(text: &str) -> Ini {
    let mut sections = Ini::new();
    let mut section = String::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| return line.strip_suffix(']'))
        {
            section = name.to_owned();
        } else if let Some((key, value)) = line.split_once('=') {
            sections
                .entry(section.clone())
                .or_default()
                .insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    return sections;
}

fn safe_relative(name: &str) -> bool {
    return !name.is_empty()
        && Path::new(name)
            .components()
            .all(|part| return matches!(part, Component::Normal(_)));
}

/// Search roots in XDG preference order, including the legacy user directory.
fn roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut roots = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| return home.as_ref().map(|home| return home.join(".local/share")))
    {
        roots.push(data.join("icons"));
    }
    if let Some(home) = home {
        roots.push(home.join(".icons"));
    }
    let dirs = std::env::var_os("XDG_DATA_DIRS")
        .unwrap_or_else(|| return "/usr/local/share:/usr/share".into());
    roots.extend(
        std::env::split_paths(&dirs)
            .filter(|path| return path.is_absolute())
            .map(|path| return path.join("icons")),
    );
    return roots;
}

/// Metadata and files whose modification invalidates rendered controls.
pub struct Theme {
    name: String,
    roots: Vec<PathBuf>,
    watched: HashMap<PathBuf, Option<SystemTime>>,
    indices: HashMap<String, Ini>,
}

impl Theme {
    pub fn new(name: String) -> Self {
        return Self::with_roots(name, roots());
    }

    fn with_roots(name: String, roots: Vec<PathBuf>) -> Self {
        let mut theme = Self {
            name,
            roots,
            watched: HashMap::new(),
            indices: HashMap::new(),
        };
        for root in theme.roots.clone() {
            theme.watch(root);
        }
        return theme;
    }

    fn watch(&mut self, path: PathBuf) {
        let modified = std::fs::metadata(&path)
            .and_then(|meta| return meta.modified())
            .ok();
        self.watched.insert(path, modified);
    }

    pub fn changed(&self, name: &str) -> bool {
        return self.name != name
            || self.watched.iter().any(|(path, old)| {
                return std::fs::metadata(path)
                    .and_then(|meta| return meta.modified())
                    .ok()
                    != *old;
            });
    }

    fn index(&mut self, name: &str) -> Ini {
        if let Some(index) = self.indices.get(name) {
            return index.clone();
        }
        let mut result = Ini::new();
        for root in self.roots.clone() {
            let directory = root.join(name);
            self.watch(directory.clone());
            let path = directory.join("index.theme");
            self.watch(path.clone());
            if result.is_empty() {
                if let Ok(text) = std::fs::read_to_string(path) {
                    result = ini(&text);
                }
            }
        }
        self.indices.insert(name.to_owned(), result.clone());
        return result;
    }

    /// Prefer a symbolic name, then the regular name, before inherited themes.
    pub fn icon(&mut self, names: &[&str], pixels: i32, scale: i32) -> Option<(Vec<u8>, bool)> {
        let mut visited = HashSet::new();
        let name = self.name.clone();
        for theme in [&name, "Adwaita", "hicolor"] {
            if let Some(path) = self.find(theme, names, pixels, scale, &mut visited) {
                self.watch(path.clone());
                match std::fs::read(&path) {
                    Ok(data) if data.len() <= 4 * 1024 * 1024 => {
                        let symbolic = path.file_stem().is_some_and(|stem| {
                            return stem.to_string_lossy().ends_with("-symbolic");
                        });
                        return Some((data, symbolic));
                    }
                    Ok(_) => tracing::warn!(
                        ?path,
                        "title bar icon exceeds 4 MiB; using built-in control"
                    ),
                    Err(err) => tracing::warn!(?path, "cannot read title bar icon: {err}"),
                }
            }
        }
        for name in names {
            for root in self
                .roots
                .clone()
                .into_iter()
                .chain([PathBuf::from("/usr/share/pixmaps")])
            {
                for extension in ["svg", "png"] {
                    let path = root.join(format!("{name}.{extension}"));
                    if let Ok(data) = std::fs::read(&path) {
                        self.watch(path);
                        if data.len() <= 4 * 1024 * 1024 {
                            return Some((data, name.ends_with("-symbolic")));
                        }
                    }
                }
            }
        }
        return None;
    }

    fn find(
        &mut self,
        theme: &str,
        names: &[&str],
        pixels: i32,
        scale: i32,
        visited: &mut HashSet<String>,
    ) -> Option<PathBuf> {
        if !safe_relative(theme) || !visited.insert(theme.to_owned()) || visited.len() > 64 {
            return None;
        }
        let index = self.index(theme);
        let header = index.get("Icon Theme");
        let mut directories = Vec::new();
        if let Some(header) = header {
            for key in ["Directories", "ScaledDirectories"] {
                if let Some(value) = header.get(key) {
                    for dir in value
                        .split(',')
                        .map(str::trim)
                        .filter(|dir| return safe_relative(dir))
                    {
                        if let Some(section) = index.get(dir) {
                            directories.push((distance(section, pixels, scale), dir));
                        }
                    }
                }
            }
        }
        directories.sort_by_key(|(distance, _)| return *distance);
        for name in names {
            for (_, dir) in &directories {
                for root in self.roots.clone() {
                    self.watch(root.join(theme).join(dir));
                    for extension in ["svg", "png"] {
                        let path = root
                            .join(theme)
                            .join(dir)
                            .join(format!("{name}.{extension}"));
                        if path.is_file() {
                            return Some(path);
                        }
                    }
                }
            }
        }
        if let Some(inherits) = header.and_then(|header| return header.get("Inherits")) {
            for parent in inherits.split(',').map(str::trim) {
                if let Some(path) = self.find(parent, names, pixels, scale, visited) {
                    return Some(path);
                }
            }
        }
        return None;
    }
}

fn distance(section: &HashMap<String, String>, pixels: i32, requested_scale: i32) -> i64 {
    let number = |key: &str, default: i64| {
        return section
            .get(key)
            .and_then(|value| return value.parse::<i64>().ok())
            .unwrap_or(default)
            .clamp(1, 4096);
    };
    let size = number("Size", 16);
    let scale = number("Scale", 1);
    let (low, high) = match section
        .get("Type")
        .map(String::as_str)
        .unwrap_or("Threshold")
    {
        "Fixed" => (size, size),
        "Scalable" => (number("MinSize", size), number("MaxSize", size)),
        _ => (
            (size - number("Threshold", 2)).max(1),
            size + number("Threshold", 2),
        ),
    };
    let physical = i64::from(pixels);
    let diff = if physical < low * scale {
        low * scale - physical
    } else {
        (physical - high * scale).max(0)
    };
    return diff * 4096 + (scale - i64::from(requested_scale)).abs();
}

/// Settings connections stay on the helper; portal calls have a short deadline.
pub struct Settings {
    #[cfg(feature = "desktop-settings")]
    portal: Option<zbus::blocking::Connection>,
    #[cfg(feature = "desktop-settings")]
    gsettings: Option<gio::Settings>,
}

impl Settings {
    pub fn new() -> Self {
        return Self {
            #[cfg(feature = "desktop-settings")]
            portal: zbus::blocking::connection::Builder::session()
                .and_then(|builder| {
                    return builder
                        .method_timeout(std::time::Duration::from_millis(250))
                        .build();
                })
                .ok(),
            #[cfg(feature = "desktop-settings")]
            gsettings: gio::SettingsSchemaSource::default()
                .and_then(|source| return source.lookup("org.gnome.desktop.interface", true))
                .filter(|schema| return schema.has_key("icon-theme"))
                .map(|schema| {
                    return gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
                }),
        };
    }

    pub fn icon_theme(&self) -> String {
        #[cfg(feature = "desktop-settings")]
        {
            use gio::prelude::*;
            let context = gio::glib::MainContext::default();
            while context.pending() {
                context.iteration(false);
            }
            if let Some(connection) = &self.portal {
                for method in ["ReadOne", "Read"] {
                    if let Ok(message) = connection.call_method(
                        Some("org.freedesktop.portal.Desktop"),
                        "/org/freedesktop/portal/desktop",
                        Some("org.freedesktop.portal.Settings"),
                        method,
                        &("org.gnome.desktop.interface", "icon-theme"),
                    ) {
                        if let Ok(value) =
                            message.body().deserialize::<zbus::zvariant::OwnedValue>()
                        {
                            let mut value: &zbus::zvariant::Value<'_> = &value;
                            // Older portals' Read returns two variant layers.
                            while let zbus::zvariant::Value::Value(inner) = value {
                                value = inner;
                            }
                            if let Ok(name) = <&str>::try_from(value) {
                                if safe_relative(name) {
                                    return name.to_owned();
                                }
                            }
                        }
                    }
                }
            }
            // Only an explicit user value outranks settings.ini. Schema defaults
            // (usually Adwaita) must not mask the theme selected by another DE.
            if let Some(settings) = &self.gsettings {
                if let Some(value) = settings.user_value("icon-theme") {
                    if let Some(name) = value.str().filter(|name| return safe_relative(name)) {
                        return name.to_owned();
                    }
                }
            }
        }
        return Self::file_icon_theme();
    }

    /// Read the local preference without waiting for a portal or session bus.
    pub fn file_icon_theme() -> String {
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                return std::env::var_os("HOME")
                    .map(|home| return PathBuf::from(home).join(".config"));
            });
        let mut configs = config_home.into_iter().collect::<Vec<_>>();
        let dirs = std::env::var_os("XDG_CONFIG_DIRS").unwrap_or_else(|| return "/etc/xdg".into());
        configs.extend(std::env::split_paths(&dirs));
        for root in configs {
            for version in ["gtk-4.0", "gtk-3.0"] {
                if let Ok(text) = std::fs::read_to_string(root.join(version).join("settings.ini")) {
                    if let Some(name) = ini(&text)
                        .get("Settings")
                        .and_then(|settings| return settings.get("gtk-icon-theme-name"))
                    {
                        let name = name.trim_matches(['\'', '"']);
                        if safe_relative(name) {
                            return name.to_owned();
                        }
                    }
                }
            }
        }
        return "Adwaita".to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_sizes_and_scales() {
        let data = ini(
            "[fixed]\nSize=16\nScale=2\nType=Fixed\n[scalable]\nSize=16\nType=Scalable\nMinSize=8\nMaxSize=64\n",
        );
        assert_eq!(distance(&data["fixed"], 32, 2), 0);
        assert!(distance(&data["fixed"], 16, 1) > distance(&data["scalable"], 16, 1));
        assert_eq!(distance(&data["scalable"], 48, 1), 0);
        assert!(!safe_relative("../escape"));
        assert!(!safe_relative("/absolute"));
        assert!(safe_relative("scalable/actions"));
    }

    #[test]
    fn theme_lookup_respects_user_roots_inheritance_and_cycles() {
        let base = std::env::temp_dir().join(format!("poly-theme-test-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let user = base.join("user");
        let system = base.join("system");
        for root in [&user, &system] {
            for name in ["child", "parent"] {
                let path = root.join(name);
                std::fs::create_dir_all(path.join("16/actions")).unwrap();
                std::fs::create_dir_all(path.join("32/actions")).unwrap();
                let parent = if name == "child" { "parent" } else { "child" };
                std::fs::write(path.join("index.theme"), format!("[Icon Theme]\nDirectories=16/actions,32/actions\nInherits={parent}\n[16/actions]\nSize=16\nType=Fixed\n[32/actions]\nSize=32\nType=Fixed\n")).unwrap();
            }
        }
        let icon = "window-close-symbolic.svg";
        std::fs::write(user.join("parent/16/actions").join(icon), b"user-16").unwrap();
        std::fs::write(system.join("parent/16/actions").join(icon), b"system-16").unwrap();
        std::fs::write(user.join("parent/32/actions").join(icon), b"user-32").unwrap();
        let mut theme = Theme::with_roots("child".to_owned(), vec![user.clone(), system.clone()]);
        assert_eq!(
            theme.icon(&["window-close-symbolic", "window-close"], 16, 1),
            Some((b"user-16".to_vec(), true))
        );
        assert_eq!(
            theme.icon(&["window-close-symbolic"], 32, 2),
            Some((b"user-32".to_vec(), true))
        );
        assert!(theme.icon(&["poly-test-missing-icon"], 16, 1).is_none());
        assert!(!theme.changed("child"));
        // Removal is deterministic even on filesystems with coarse mtimes.
        std::fs::remove_file(user.join("parent/16/actions").join(icon)).unwrap();
        assert!(theme.changed("child"));
        let mut theme = Theme::with_roots("child".to_owned(), vec![user.clone(), system.clone()]);
        std::fs::write(
            user.join("child/16/actions/window-close.svg"),
            b"child-regular",
        )
        .unwrap();
        assert_eq!(
            theme.icon(&["window-close-symbolic", "window-close"], 16, 1),
            Some((b"child-regular".to_vec(), false))
        );
        for root in [&user, &system] {
            for name in ["child", "parent"] {
                for dir in ["16/actions", "32/actions"] {
                    let path = root.join(name).join(dir);
                    for entry in std::fs::read_dir(&path).unwrap() {
                        std::fs::remove_file(entry.unwrap().path()).unwrap();
                    }
                    std::fs::remove_dir(&path).unwrap();
                    std::fs::remove_dir(path.parent().unwrap()).unwrap();
                }
                std::fs::remove_file(root.join(name).join("index.theme")).unwrap();
                std::fs::remove_dir(root.join(name)).unwrap();
            }
            std::fs::remove_dir(root).unwrap();
        }
        std::fs::remove_dir(base).unwrap();
    }
}
