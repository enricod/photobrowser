//! The bar under the header showing the open folder's path.

use std::path::{Component, Path, PathBuf};

use adw::prelude::*;
use gtk::glib;

/// A folder path as shown to the user: where it lives (`~`, `/`, `smb://nas01.local`)
/// and the folders below that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayPath {
    head: String,
    parts: Vec<String>,
}

impl DisplayPath {
    fn new(head: impl Into<String>, parts: Vec<String>) -> DisplayPath {
        DisplayPath {
            head: head.into(),
            parts,
        }
    }

    /// `head` followed by `tail`, e.g. "smb://nas01.local" + ["a", "b"].
    fn join(&self, tail: &[String]) -> String {
        let mut s = self.head.clone();
        for (i, part) in tail.iter().enumerate() {
            if i > 0 || !s.ends_with('/') {
                s.push('/');
            }
            s.push_str(part);
        }
        s
    }

    /// The whole path, e.g. "smb://nas01.local/enrico-documents/Pictures".
    pub fn full(&self) -> String {
        self.join(&self.parts)
    }
}

/// A folder path for display, with the home folder shortened to `~` (e.g. "~/Docs") and
/// network shares mounted by GVFS shown by their address (e.g. "smb://nas01.local/docs").
pub fn display_dir(path: &Path) -> String {
    display_path(path, &glib::home_dir()).full()
}

pub fn display_path(path: &Path, home: &Path) -> DisplayPath {
    if let Some(remote) = gvfs_display_path(path) {
        return remote;
    }
    // A root or empty home would turn every path into "~/…".
    // `strip_prefix` compares whole components, so "/home/enrico2" is not under "/home/enrico".
    if home.parent().is_some()
        && let Ok(rest) = path.strip_prefix(home)
    {
        return DisplayPath::new("~", names(rest));
    }
    if path.is_absolute() {
        DisplayPath::new("/", names(path))
    } else {
        DisplayPath::new("", names(path))
    }
}

/// The folder path as breadcrumbs, from the place it starts at: each item is a label and the
/// folder it opens. The first item is home (`~`), the filesystem root (`/`) or the root of a
/// network share, labelled as `display_path` shows it; the others are the folders below it.
/// Empty for a relative path.
pub fn breadcrumbs(folder: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    if !folder.is_absolute() {
        return Vec::new();
    }
    let comps: Vec<Component> = folder.components().collect();
    // Components before the start: the root `/`, then, for a GVFS mount, its four folders
    // (`run/user/<uid>/gvfs/<mount>`), or, under home, the home folder's own.
    let start = if gvfs_display_path(folder).is_some() {
        6
    } else if home.parent().is_some() && folder.starts_with(home) {
        home.components().count()
    } else {
        1
    };
    let mut path: PathBuf = comps[..start].iter().collect();
    let mut out = vec![(display_path(&path, home).full(), path.clone())];
    for comp in &comps[start..] {
        if let Component::Normal(name) = comp {
            path.push(name);
            out.push((name.to_string_lossy().into_owned(), path.clone()));
        }
    }
    out
}

fn names(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// A path inside a GVFS FUSE mount (`/run/user/<uid>/gvfs/<mount>/…`) as the address of the
/// share it belongs to, or `None` for any other path or a mount type it doesn't know.
fn gvfs_display_path(path: &Path) -> Option<DisplayPath> {
    let all = names(path);
    let [run, user, uid, gvfs, mount, rest @ ..] = all.as_slice() else {
        return None;
    };
    if !path.is_absolute()
        || run != "run"
        || user != "user"
        || !uid.bytes().all(|b| b.is_ascii_digit())
        || gvfs != "gvfs"
    {
        return None;
    }
    let (kind, params) = mount.split_once(':')?;
    let param = |key: &str| {
        params.split(',').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == key).then(|| unescape(v))
        })
    };
    // "user@host:port", the authority part of the address.
    let authority = |host: String| {
        let mut s = String::new();
        if let Some(user) = param("user") {
            s.push_str(&user);
            s.push('@');
        }
        s.push_str(&host);
        if let Some(port) = param("port") {
            s.push(':');
            s.push_str(&port);
        }
        s
    };
    let mut parts = Vec::new();
    let head = match kind {
        "smb-share" => {
            parts.extend(param("share"));
            format!("smb://{}", authority(param("server")?))
        }
        "smb-server" => format!("smb://{}", authority(param("server")?)),
        "afp-volume" => {
            parts.extend(param("volume"));
            format!("afp://{}", authority(param("host")?))
        }
        "dav" => {
            let scheme = if param("ssl").as_deref() == Some("true") {
                "davs"
            } else {
                "dav"
            };
            parts.extend(
                param("prefix")
                    .map(|p| names(Path::new(&p)))
                    .unwrap_or_default(),
            );
            format!("{scheme}://{}", authority(param("host")?))
        }
        "nfs" => {
            parts.extend(
                param("prefix")
                    .map(|p| names(Path::new(&p)))
                    .unwrap_or_default(),
            );
            format!("nfs://{}", authority(param("host")?))
        }
        "sftp" | "ftp" | "ftps" | "ftpis" | "afc" | "mtp" | "gphoto2" => {
            let host = param("host").or_else(|| param("server"))?;
            format!("{kind}://{}", authority(host))
        }
        _ => return None,
    };
    parts.extend(rest.iter().cloned());
    Some(DisplayPath::new(head, parts))
}

/// GVFS escapes characters that would break a mount name, e.g. "%2C" for ",".
fn unescape(s: &str) -> String {
    glib::Uri::unescape_string(s, None::<&str>)
        .map(|u| u.to_string())
        .unwrap_or_else(|| s.to_owned())
}

/// Shown in the grid and the viewer, hidden while no folder is open.
#[derive(Clone)]
pub struct PathBar {
    pub root: gtk::Box,
    /// "Show folders": the folder panel on the right, where the path is navigated.
    pub show_folders: gtk::CheckButton,
    /// "Scanning…" with a spinner, while the folder is being read.
    scanning: gtk::Box,
}

impl PathBar {
    pub fn new() -> PathBar {
        // Only the controls are left here: the path is navigated in the folder panel.
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_top(4)
            .margin_bottom(4)
            .visible(false)
            .build();
        let spacer = gtk::Box::builder().hexpand(true).build();
        root.append(&spacer);
        let show_folders = gtk::CheckButton::builder()
            .label("Show folders")
            .valign(gtk::Align::Center)
            .build();
        show_folders.add_css_class("caption");
        let scanning = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .visible(false)
            .tooltip_text("Reading the folder's photos")
            .build();
        scanning.append(&adw::Spinner::new());
        let scanning_label = gtk::Label::new(Some("Scanning…"));
        scanning_label.add_css_class("caption");
        scanning_label.add_css_class("dim-label");
        scanning.append(&scanning_label);
        root.append(&scanning);
        root.append(&show_folders);
        PathBar {
            root,
            show_folders,
            scanning,
        }
    }

    /// Shows the bar while a folder is open, hides it otherwise.
    pub fn set_folder(&self, folder: Option<&Path>) {
        self.root.set_visible(folder.is_some());
    }
}

impl PathBar {
    pub fn set_scanning(&self, on: bool) {
        self.scanning.set_visible(on);
    }
}

impl Default for PathBar {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARE: &str = "/run/user/1000/gvfs/smb-share:server=nas01.local,share=enrico-documents";

    fn show(p: &str) -> String {
        display_path(Path::new(p), Path::new("/home/enrico")).full()
    }

    #[test]
    fn display_dir_shortens_home() {
        assert_eq!(show("/home/enrico/Docs"), "~/Docs");
        assert_eq!(show("/home/enrico/Pictures/2026"), "~/Pictures/2026");
        assert_eq!(show("/home/enrico"), "~");
        assert_eq!(show("/run/media/enrico/USB"), "/run/media/enrico/USB");
        assert_eq!(show("/home/enrico2/x"), "/home/enrico2/x");
        assert_eq!(show("/"), "/");
        assert_eq!(
            display_path(Path::new("/srv/x"), Path::new("/")).full(),
            "/srv/x"
        );
    }

    #[test]
    fn gvfs_smb_share_shown_as_address() {
        assert_eq!(
            show(&format!("{SHARE}/Pictures/photographs/2023")),
            "smb://nas01.local/enrico-documents/Pictures/photographs/2023"
        );
        assert_eq!(show(SHARE), "smb://nas01.local/enrico-documents");
        assert_eq!(
            show("/run/user/1000/gvfs/smb-share:domain=WG,server=nas,share=a%2Cb,user=me/x"),
            "smb://me@nas/a,b/x"
        );
    }

    #[test]
    fn gvfs_other_mounts_shown_as_address() {
        assert_eq!(
            show("/run/user/1000/gvfs/sftp:host=pi.local,port=2222,user=enrico/home/pics"),
            "sftp://enrico@pi.local:2222/home/pics"
        );
        assert_eq!(
            show(
                "/run/user/1000/gvfs/dav:host=cloud.example,ssl=true,prefix=%2Fremote.php%2Fdav/Photos"
            ),
            "davs://cloud.example/remote.php/dav/Photos"
        );
        assert_eq!(
            show("/run/user/1000/gvfs/nfs:host=nas,prefix=%2Fexport%2Fphotos/2024"),
            "nfs://nas/export/photos/2024"
        );
        assert_eq!(
            show("/run/user/1000/gvfs/ftp:host=ftp.example/pub"),
            "ftp://ftp.example/pub"
        );
    }

    #[test]
    fn unknown_or_partial_gvfs_paths_stay_as_they_are() {
        for p in [
            "/run/user/1000/gvfs/weird:thing=1/x",
            "/run/user/1000/gvfs/no-colon/x",
            "/run/user/1000/gvfs",
            "/run/user/abc/gvfs/smb-share:server=a,share=b",
            "/run/user/1000/gvfs/smb-share:share=b/x",
        ] {
            assert_eq!(show(p), p);
        }
    }

    /// (label, folder) pairs of `breadcrumbs`, for compact assertions.
    fn crumbs(p: &str) -> Vec<(String, String)> {
        breadcrumbs(Path::new(p), Path::new("/home/enrico"))
            .into_iter()
            .map(|(label, path)| (label, path.to_string_lossy().into_owned()))
            .collect()
    }

    fn pair(label: &str, path: &str) -> (String, String) {
        (label.to_owned(), path.to_owned())
    }

    #[test]
    fn breadcrumbs_start_at_home_root_or_share() {
        assert_eq!(
            crumbs("/home/enrico/Foto/2026/trip-lisbon"),
            [
                pair("~", "/home/enrico"),
                pair("Foto", "/home/enrico/Foto"),
                pair("2026", "/home/enrico/Foto/2026"),
                pair("trip-lisbon", "/home/enrico/Foto/2026/trip-lisbon"),
            ]
        );
        assert_eq!(crumbs("/home/enrico"), [pair("~", "/home/enrico")]);
        assert_eq!(crumbs("/"), [pair("/", "/")]);
        assert_eq!(
            crumbs("/srv/photos/x"),
            [
                pair("/", "/"),
                pair("srv", "/srv"),
                pair("photos", "/srv/photos"),
                pair("x", "/srv/photos/x"),
            ]
        );
    }

    #[test]
    fn breadcrumbs_of_a_share_start_at_its_address() {
        let shown = breadcrumbs(
            Path::new(&format!("{SHARE}/Pictures/2023")),
            Path::new("/home/enrico"),
        );
        let labels: Vec<&str> = shown.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            labels,
            ["smb://nas01.local/enrico-documents", "Pictures", "2023"]
        );
        assert_eq!(shown[0].1, PathBuf::from(SHARE));
        assert_eq!(shown[2].1, PathBuf::from(format!("{SHARE}/Pictures/2023")));
    }

    #[test]
    fn breadcrumbs_of_a_relative_path_are_empty() {
        assert!(breadcrumbs(Path::new("a/b"), Path::new("/home/enrico")).is_empty());
    }
}
