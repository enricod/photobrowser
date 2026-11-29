//! The folder tree on the left: the home folder, and beneath it the folders, each opened
//! with its arrow. The open folder is selected and its parents are expanded to show it.
//!
//! The tree is read when it is built and whenever the open folder's subfolders change. A
//! folder outside home gets a root of its own, since the tree cannot reach above home.

use std::cell::RefCell;
use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

/// The folders directly inside `folder`, hidden ones left out, sorted ignoring case. A
/// folder that cannot be read has none.
pub fn subfolders(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().as_bytes().first() != Some(&b'.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort_by_cached_key(|p| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
    out
}

/// A folder's label in the tree: its own name.
fn folder_label(folder: &Path) -> String {
    folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.display().to_string())
}

/// The folder a row of the tree stands for.
fn path_of(obj: &glib::Object) -> Option<PathBuf> {
    obj.downcast_ref::<glib::BoxedAnyObject>()
        .map(|b| b.borrow::<PathBuf>().clone())
}

/// Gives a row the look of the open folder, and takes it away otherwise.
fn mark_selected(row: &impl gtk::prelude::IsA<gtk::Widget>, selected: bool) {
    if selected {
        row.add_css_class("pb-tree-selected");
    } else {
        row.remove_css_class("pb-tree-selected");
    }
}

/// Marks every visible row of the tree that is `folder`, the open folder, and unmarks the
/// others. The mark follows the open folder, not GTK's selection, which does not always
/// show on these rows.
fn mark_rows(widget: &gtk::Widget, folder: Option<&Path>) {
    if widget.has_css_class("pb-tree-row") {
        let open = match (widget.tooltip_text(), folder) {
            (Some(text), Some(folder)) => Path::new(text.as_str()) == folder,
            _ => false,
        };
        mark_selected(widget, open);
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        mark_rows(&c, folder);
        child = c.next_sibling();
    }
}

fn folder_store(paths: &[PathBuf]) -> gio::ListStore {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    let objects: Vec<glib::BoxedAnyObject> = paths
        .iter()
        .map(|p| glib::BoxedAnyObject::new(p.clone()))
        .collect();
    store.splice(0, 0, &objects);
    store
}

/// The roots of the tree: home, then the folders the user added (those that still exist),
/// then the open folder when it lies outside home and is not already one of them.
fn roots_for(folder: Option<&Path>, home: &Path, saved: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = vec![home.to_path_buf()];
    for path in saved {
        if path.is_dir() && !roots.contains(path) {
            roots.push(path.clone());
        }
    }
    if let Some(folder) = folder
        && !folder.starts_with(home)
        && !roots.iter().any(|r| r == folder)
    {
        roots.push(folder.to_path_buf());
    }
    roots
}

/// The rows that must be expanded for `folder`'s row to be visible: `root` and the folders
/// between it and `folder`, which is left out. Empty when `folder` is `root`.
fn ancestors_below_root(root: &Path, folder: &Path) -> Vec<PathBuf> {
    let Ok(rest) = folder.strip_prefix(root) else {
        return Vec::new();
    };
    let parts: Vec<_> = rest
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let mut out = vec![root.to_path_buf()];
    let mut path = root.to_path_buf();
    for part in parts.iter().take(parts.len() - 1) {
        path.push(part.as_os_str());
        out.push(path.clone());
    }
    out
}

/// What the tree last showed: the open folder, its subfolders and the saved roots.
#[derive(Default, PartialEq)]
struct Shown {
    folder: Option<PathBuf>,
    subfolders: Vec<PathBuf>,
    saved: Vec<PathBuf>,
}

#[derive(Clone)]
pub struct FolderTree {
    pub root: gtk::Box,
    header: gtk::Box,
    scanning: gtk::Box,
    list: gtk::ListView,
    home: PathBuf,
    roots: Rc<RefCell<Vec<PathBuf>>>,
    shown: Rc<RefCell<Shown>>,
}

impl FolderTree {
    /// `open` is called with the folder the user picks.
    /// `forget` is called with a saved root the user asks to remove.
    pub fn new(open: impl Fn(PathBuf) + 'static, forget: impl Fn(PathBuf) + 'static) -> FolderTree {
        let open: Rc<dyn Fn(PathBuf)> = Rc::new(open);
        let forget: Rc<dyn Fn(PathBuf)> = Rc::new(forget);
        let shown: Rc<RefCell<Shown>> = Rc::default();
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let expander = gtk::TreeExpander::new();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("pb-tree-row");
            row.set_margin_top(3);
            row.set_margin_bottom(3);
            row.append(&gtk::Image::from_icon_name("folder-symbolic"));
            row.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .build(),
            );
            expander.set_child(Some(&row));
            item.set_child(Some(&expander));
        });
        let bound = shown.clone();
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(expander), Some(list_row)) = (
                item.child().and_downcast::<gtk::TreeExpander>(),
                item.item().and_downcast::<gtk::TreeListRow>(),
            ) else {
                return;
            };
            expander.set_list_row(Some(&list_row));
            let Some(path) = list_row.item().and_then(|o| path_of(&o)) else {
                return;
            };
            if let Some(row) = expander.child().and_downcast::<gtk::Box>()
                && let Some(label) = row.last_child().and_downcast::<gtk::Label>()
            {
                label.set_label(&folder_label(&path));
                row.set_tooltip_text(Some(&path.to_string_lossy()));
                let open = bound.borrow().folder.as_deref() == Some(path.as_path());
                mark_selected(&row, open);
            }
        });

        let list = gtk::ListView::builder()
            .factory(&factory)
            .single_click_activate(true)
            .build();
        list.add_css_class("navigation-sidebar");
        let o = open.clone();
        list.connect_activate(move |view, position| {
            let path = view
                .model()
                .and_then(|m| m.item(position))
                .and_then(|o| o.downcast::<gtk::TreeListRow>().ok())
                .and_then(|row| row.item())
                .and_then(|obj| path_of(&obj));
            if let Some(path) = path {
                o(path);
            }
        });
        // Right-click on a saved root offers to remove it from the tree.
        let target: Rc<RefCell<Option<PathBuf>>> = Rc::default();
        let remove = gtk::Button::with_label("Remove from tree");
        remove.add_css_class("flat");
        let menu = gtk::Popover::new();
        menu.set_child(Some(&remove));
        menu.set_parent(&list);
        {
            let (menu, target, forget) = (menu.clone(), target.clone(), forget.clone());
            remove.connect_clicked(move |_| {
                menu.popdown();
                if let Some(path) = target.borrow_mut().take() {
                    forget(path);
                }
            });
        }
        let click = gtk::GestureClick::builder().button(3).build();
        {
            let (list_w, shown, target, menu) =
                (list.clone(), shown.clone(), target.clone(), menu.clone());
            click.connect_pressed(move |_, _, x, y| {
                let Some(mut widget) = list_w.pick(x, y, gtk::PickFlags::DEFAULT) else {
                    return;
                };
                // The row's box carries its folder as its tooltip.
                let path = loop {
                    if let Some(text) = widget.tooltip_text() {
                        break Some(PathBuf::from(text.as_str()));
                    }
                    match widget.parent() {
                        Some(parent) => widget = parent,
                        None => break None,
                    }
                };
                let Some(path) = path.filter(|p| shown.borrow().saved.contains(p)) else {
                    return;
                };
                *target.borrow_mut() = Some(path);
                menu.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                menu.popup();
            });
        }
        list.add_controller(click);

        let scroller = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();

        // The header: the controls the window puts at its start, then the scanning hint.
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.set_margin_start(8);
        header.set_margin_end(8);
        header.set_margin_top(6);
        header.set_margin_bottom(6);
        let spacer = gtk::Box::builder().hexpand(true).build();
        header.append(&spacer);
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
        header.append(&scanning);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&header);
        root.append(&scroller);

        let home = glib::home_dir();
        let tree = FolderTree {
            root,
            header,
            scanning,
            list,
            home: home.clone(),
            roots: Rc::new(RefCell::new(Vec::new())),
            shown,
        };
        tree.set_roots(roots_for(None, &home, &[]));
        tree
    }

    /// Puts `widget` at the start of the header, where it stays while the tree scrolls.
    pub fn set_leading(&self, widget: &impl gtk::prelude::IsA<gtk::Widget>) {
        self.header.prepend(widget);
    }

    pub fn set_scanning(&self, on: bool) {
        self.scanning.set_visible(on);
    }

    /// Brings the tree in line with the open folder, its subfolders and the saved roots. The
    /// tree is rebuilt only when one of them changed, keeping the rows the user expanded.
    pub fn update(&self, folder: Option<&Path>, subfolders: &[PathBuf], saved: &[PathBuf]) {
        let next = Shown {
            folder: folder.map(Path::to_path_buf),
            subfolders: subfolders.to_vec(),
            saved: saved.to_vec(),
        };
        if *self.shown.borrow() == next {
            return;
        }
        let roots = roots_for(folder, &self.home, saved);
        let rebuild =
            *self.roots.borrow() != roots || self.shown.borrow().subfolders != next.subfolders;
        *self.shown.borrow_mut() = next;
        if rebuild {
            self.set_roots(roots);
        }
        match folder {
            Some(folder) => self.reveal(folder),
            None => {
                if let Some(selection) = self.selection() {
                    selection.unselect_all();
                }
            }
        }
        mark_rows(self.list.upcast_ref(), folder);
    }

    /// Rebuilds the tree on `roots`, expanding again the rows that were expanded.
    fn set_roots(&self, roots: Vec<PathBuf>) {
        let expanded: HashSet<PathBuf> = self
            .rows()
            .into_iter()
            .filter(|(_, row, _)| row.is_expanded())
            .map(|(_, _, path)| path)
            .collect();

        let store = folder_store(&roots);
        let model = gtk::TreeListModel::new(store, false, false, |obj| {
            let folder = path_of(obj)?;
            let children = subfolders(&folder);
            (!children.is_empty()).then(|| folder_store(&children).upcast())
        });
        let selection = gtk::SingleSelection::new(Some(model));
        self.list.set_model(Some(&selection));
        *self.roots.borrow_mut() = roots;

        // Expanding a row adds its children, which may be in `expanded` too: repeat until
        // nothing more opens.
        loop {
            let mut opened = false;
            for (_, row, path) in self.rows() {
                if expanded.contains(&path) && !row.is_expanded() {
                    row.set_expanded(true);
                    opened = true;
                }
            }
            if !opened {
                break;
            }
        }
    }

    /// Expands the rows above `folder` and selects it, so that it is in view.
    fn reveal(&self, folder: &Path) {
        let Some(root) = self
            .roots
            .borrow()
            .iter()
            .filter(|r| folder.starts_with(r))
            .max_by_key(|r| r.components().count())
            .cloned()
        else {
            return;
        };
        for ancestor in ancestors_below_root(&root, folder) {
            if let Some((_, row, _)) = self.row_of(&ancestor) {
                row.set_expanded(true);
            }
        }
        let Some((position, _, _)) = self.row_of(folder) else {
            return;
        };
        if let Some(selection) = self.selection() {
            selection.set_selected(position);
        }
        self.list
            .scroll_to(position, gtk::ListScrollFlags::SELECT, None);
    }

    fn selection(&self) -> Option<gtk::SingleSelection> {
        self.list.model().and_downcast::<gtk::SingleSelection>()
    }

    /// Every visible row, with its position and folder.
    fn rows(&self) -> Vec<(u32, gtk::TreeListRow, PathBuf)> {
        let Some(selection) = self.selection() else {
            return Vec::new();
        };
        (0..selection.n_items())
            .filter_map(|i| {
                let row = selection.item(i)?.downcast::<gtk::TreeListRow>().ok()?;
                let path = path_of(&row.item()?)?;
                Some((i, row, path))
            })
            .collect()
    }

    fn row_of(&self, folder: &Path) -> Option<(u32, gtk::TreeListRow, PathBuf)> {
        self.rows().into_iter().find(|(_, _, path)| path == folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn expands_the_root_and_the_folders_down_to_the_open_one() {
        assert_eq!(
            ancestors_below_root(Path::new("/h"), Path::new("/h/a/b/c")),
            paths(&["/h", "/h/a", "/h/a/b"])
        );
        assert_eq!(
            ancestors_below_root(Path::new("/h"), Path::new("/h/a")),
            paths(&["/h"])
        );
    }

    #[test]
    fn nothing_to_expand_for_the_root_itself_or_outside_it() {
        assert!(ancestors_below_root(Path::new("/h"), Path::new("/h")).is_empty());
        assert!(ancestors_below_root(Path::new("/h"), Path::new("/srv/p")).is_empty());
    }

    #[test]
    fn a_folder_outside_home_gets_a_root_of_its_own() {
        let home = Path::new("/h");
        assert_eq!(roots_for(None, home, &[]), paths(&["/h"]));
        assert_eq!(
            roots_for(Some(Path::new("/h/x")), home, &[]),
            paths(&["/h"])
        );
        assert_eq!(
            roots_for(Some(Path::new("/srv/p")), home, &[]),
            paths(&["/h", "/srv/p"])
        );
    }

    #[test]
    fn subfolders_are_visible_directories_sorted_ignoring_case() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b", "A", ".hidden"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("c.jpg"), b"x").unwrap();
        let names: Vec<_> = subfolders(dir.path())
            .iter()
            .map(|p| folder_label(p))
            .collect();
        assert_eq!(names, ["A", "b"]);
    }
}
