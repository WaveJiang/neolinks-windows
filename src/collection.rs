//! A collection changes less often than the photo being decoded. Its own
//! generation lets paging continue during a slow directory scan or EXIF sort.
use crate::{info, photos};
use std::{
    collections::HashSet,
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
        UI::{
            Shell::StrCmpLogicalW,
            WindowsAndMessaging::{PostMessageW, WM_APP},
        },
    },
};

pub const READY: u32 = WM_APP + 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Field {
    #[default]
    Name,
    Taken,
    Modified,
    Size,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Order {
    pub field: Field,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// A single file followed by its folder, or one whole folder. Directory
    /// changes refresh and extend this list naturally.
    Folder,
    /// Explicit multi-file selection. Refresh may only prune missing members.
    Selection,
}

pub enum Change {
    Open(Vec<PathBuf>, Option<Order>, Scope),
    Reorder(Vec<PathBuf>, Order),
    Refresh(Vec<PathBuf>, Option<Order>, Scope),
    Empty,
}

enum Job {
    Open(Vec<PathBuf>),
    Sort(Vec<PathBuf>, Order),
    Refresh {
        dir: PathBuf,
        keep: Option<PathBuf>,
        order: Order,
    },
    RefreshSelection(Vec<PathBuf>),
}

pub struct Library {
    latest: Arc<AtomicU64>,
    jobs: Sender<(u64, Job)>,
    results: Receiver<(u64, Change)>,
    preferred: Arc<Mutex<Order>>,
}

pub fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.last_write_time()))
}

impl Library {
    pub fn new(hwnd: HWND) -> Self {
        let (jobs, requests) = channel();
        let (replies, results) = channel();
        let latest = Arc::new(AtomicU64::new(0));
        let epoch = latest.clone();
        let preferred = Arc::new(Mutex::new(Order::default()));
        let preferred_worker = preferred.clone();
        let handle = hwnd.0 as usize;
        thread::spawn(move || {
            // Folder scanning probes optional WIC codecs (RAW/JXL) on this thread.
            let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            while let Ok((id, job)) = requests.recv() {
                let current = || epoch.load(Ordering::Acquire) == id;
                if !current() {
                    continue;
                }
                let send = |change| {
                    if current() && replies.send((id, change)).is_ok() {
                        unsafe {
                            let _ =
                                PostMessageW(Some(HWND(handle as _)), READY, WPARAM(0), LPARAM(0));
                        }
                    }
                };
                match job {
                    Job::Open(paths) => {
                        let natural = preferred_worker
                            .lock()
                            .map(|order| *order)
                            .unwrap_or_default();
                        collect(paths, natural, current, send)
                    }
                    Job::Sort(paths, order) => {
                        if let Some(files) = sorted(paths, order, current) {
                            send(Change::Reorder(files, order));
                        }
                    }
                    Job::Refresh { dir, keep, order } => {
                        if let Some(files) = refreshed(&dir, keep.as_deref(), order, current) {
                            send(Change::Refresh(files, Some(order), Scope::Folder));
                        }
                    }
                    Job::RefreshSelection(paths) => {
                        if let Some(files) = selection_refreshed(paths, current) {
                            send(Change::Refresh(files, None, Scope::Selection));
                        }
                    }
                }
            }
            if initialized {
                unsafe { CoUninitialize() };
            }
        });
        Self {
            latest,
            jobs,
            results,
            preferred,
        }
    }

    fn submit(&self, job: Job) {
        let id = self.latest.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.jobs.send((id, job));
    }
    pub fn open(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            self.submit(Job::Open(paths));
        }
    }
    pub fn sort(&self, paths: Vec<PathBuf>, order: Order) {
        self.submit(Job::Sort(paths, order));
    }
    pub fn set_preferred(&self, order: Order) {
        if let Ok(mut pref) = self.preferred.lock() {
            *pref = order;
        }
    }
    /// Background rescan of `dir` that never disturbs current decode state on
    /// arrival (`Change::Refresh`), unlike `Open` or `Reorder` from manual jobs.
    pub fn refresh(&self, dir: PathBuf, keep: Option<PathBuf>, order: Order) {
        self.submit(Job::Refresh { dir, keep, order });
    }
    /// Validate an explicit selection in order. Never scans the folder, so
    /// unselected siblings can neither enter nor replace the selection.
    pub fn refresh_selection(&self, paths: Vec<PathBuf>) {
        self.submit(Job::RefreshSelection(paths));
    }
    pub fn take(&self) -> Option<Change> {
        let (id, change) = self.results.try_recv().ok()?;
        (self.latest.load(Ordering::Acquire) == id).then_some(change)
    }
}

fn collect(
    paths: Vec<PathBuf>,
    natural: Order,
    current: impl Fn() -> bool,
    mut send: impl FnMut(Change),
) {
    let paths: Vec<_> = paths
        .into_iter()
        .map(|p| std::path::absolute(&p).unwrap_or(p))
        .collect();
    if let [path] = paths.as_slice() {
        if !path.is_dir() {
            // Start decoding immediately, even for files with unusual extensions.
            send(Change::Open(
                vec![path.clone()],
                Some(natural),
                Scope::Folder,
            ));
            let Some(dir) = path.parent() else { return };
            let Some(mut files) = folder(dir, &current) else {
                return;
            };
            if let Some(i) = files.iter().position(|p| p == path).or_else(|| {
                files
                    .iter()
                    .position(|p| p.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
            }) {
                // Keep the exact path identity used by the active decode.
                files[i] = path.clone();
            } else {
                files.push(path.clone());
            }
            if let Some(files) = sorted(files, natural, current) {
                send(Change::Reorder(files, natural));
            }
            return;
        }
    }
    let explicit = paths.len() > 1;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for path in paths {
        if !current() {
            return;
        }
        if path.is_dir() {
            let Some(entries) = folder(&path, &current) else {
                return;
            };
            let Some(files) = sorted(entries, natural, &current) else {
                return;
            };
            result.extend(files.into_iter().filter(|p| seen.insert(p.clone())));
        } else if photos::supported(&path) && path.is_file() && seen.insert(path.clone()) {
            result.push(path);
        }
    }
    if result.is_empty() {
        send(Change::Empty);
    } else {
        let scope = if explicit {
            Scope::Selection
        } else {
            Scope::Folder
        };
        send(Change::Open(result, (!explicit).then_some(natural), scope));
    }
}

fn folder(path: &Path, current: impl Fn() -> bool) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            if !current() {
                return None;
            }
            let file = entry.path();
            if photos::supported(&file) && entry.file_type().is_ok_and(|t| t.is_file()) {
                files.push(file);
            }
        }
    }
    Some(files)
}

fn refreshed(
    dir: &Path,
    keep: Option<&Path>,
    order: Order,
    current: impl Fn() -> bool,
) -> Option<Vec<PathBuf>> {
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut files = folder(&dir, &current)?;
    if let Some(keep) = keep.filter(|p| p.is_file()) {
        if !files.iter().any(|p| p == keep) {
            files.push(keep.to_path_buf());
        }
    }
    sorted(files, order, current)
}

fn selection_refreshed(paths: Vec<PathBuf>, current: impl Fn() -> bool) -> Option<Vec<PathBuf>> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        if !current() {
            return None;
        }
        if path.is_file() {
            files.push(path);
        }
    }
    Some(files)
}

fn sorted(paths: Vec<PathBuf>, order: Order, current: impl Fn() -> bool) -> Option<Vec<PathBuf>> {
    let mut rows = Vec::with_capacity(paths.len());
    for path in paths {
        if !current() {
            return None;
        }
        let name = HSTRING::from(path.file_name().unwrap_or_default());
        let key = match order.field {
            Field::Name => Some(0),
            Field::Taken => info::capture_sort_key(&path),
            Field::Modified => fs::metadata(&path).ok().map(|m| m.last_write_time()),
            Field::Size => fs::metadata(&path).ok().map(|m| m.len()),
        };
        rows.push((key, name, path));
    }
    rows.sort_unstable_by(|(a, an, ap), (b, bn, bp)| {
        let names = || {
            unsafe { StrCmpLogicalW(an, bn) }
                .cmp(&0)
                .then_with(|| ap.cmp(bp))
        };
        let result = match (a, b) {
            (Some(_), None) => return std::cmp::Ordering::Less,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            _ => a.cmp(b).then_with(names),
        };
        if order.descending {
            result.reverse()
        } else {
            result
        }
    });
    Some(rows.into_iter().map(|(_, _, p)| p).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_changes(input: Vec<PathBuf>, natural: Order) -> Vec<Change> {
        let mut result = Vec::new();
        collect(input, natural, || true, |change| result.push(change));
        result
    }

    fn values(change: Change) -> Vec<PathBuf> {
        match change {
            Change::Open(v, _, _) | Change::Reorder(v, _) | Change::Refresh(v, _, _) => v,
            Change::Empty => Vec::new(),
        }
    }

    #[test]
    fn opens_scoped_selections_and_only_the_top_folder_layer() {
        let dir = std::env::temp_dir().join(format!("neolinks-collection-{}", std::process::id()));
        let sub = dir.join("inner");
        fs::create_dir_all(&sub).unwrap();
        let a = dir.join("图片2.JPG");
        let b = dir.join("图片10.PNG");
        let c = sub.join("inside.jpg");
        let text = dir.join("图片1.txt");
        for (n, p) in [&a, &b, &c, &text].into_iter().enumerate() {
            fs::write(p, vec![0; n + 1]).unwrap();
        }
        let open = |input| -> Vec<Vec<PathBuf>> {
            collect_changes(input, Order::default())
                .into_iter()
                .map(values)
                .collect()
        };
        assert_eq!(
            open(vec![b.clone()]),
            [vec![b.clone()], vec![a.clone(), b.clone()]]
        );
        assert_eq!(open(vec![dir.clone()]), [vec![a.clone(), b.clone()]]);
        assert_eq!(
            open(vec![c.clone(), a.clone(), c.clone(), text.clone()]),
            [vec![c.clone(), a.clone()]]
        );
        assert_eq!(
            open(vec![b.clone(), dir.clone()]),
            [vec![b.clone(), a.clone()]]
        );
        let order = Order {
            field: Field::Size,
            descending: true,
        };
        assert_eq!(
            sorted(vec![a.clone(), b.clone()], order, || true).unwrap(),
            [b.clone(), a.clone()]
        );
        assert!(sorted(vec![a.clone()], order, || false).is_none());
        for p in [a, b, c, text] {
            fs::remove_file(p).unwrap();
        }
        assert_eq!(
            refreshed(&dir, None, Order::default(), || true).unwrap(),
            Vec::<PathBuf>::new()
        );
        assert_eq!(open(vec![sub.clone()]), [Vec::<PathBuf>::new()]);
        fs::remove_dir(sub).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn explicit_selection_prunes_missing_members_without_scanning_siblings() {
        let dir = std::env::temp_dir().join(format!(
            "neolinks-collection-selection-{}",
            std::process::id()
        ));
        let sub = dir.join("other");
        fs::create_dir_all(&sub).unwrap();
        let a = dir.join("A.jpg");
        let b = dir.join("B.jpg");
        let c = sub.join("C.jpg");
        let d = dir.join("D.jpg");
        for p in [&a, &b, &c] {
            fs::write(p, [1]).unwrap();
        }

        let changes = collect_changes(vec![c.clone(), a.clone()], Order::default());
        assert_eq!(changes.len(), 1);
        match &changes[0] {
            Change::Open(files, order, scope) => {
                assert_eq!(files, &vec![c.clone(), a.clone()]);
                assert_eq!(*order, None);
                assert_eq!(*scope, Scope::Selection);
            }
            _ => panic!("expected explicit Open"),
        }

        // Adding an unrelated D and a same-folder sibling B never enters the range.
        fs::write(&b, [2]).unwrap();
        fs::write(&d, [3]).unwrap();
        assert_eq!(
            selection_refreshed(vec![c.clone(), a.clone()], || true).unwrap(),
            vec![c.clone(), a.clone()]
        );
        // A disappeared member is removed while members in other folders stay.
        fs::remove_file(&c).unwrap();
        assert_eq!(
            selection_refreshed(vec![c.clone(), a.clone()], || true).unwrap(),
            vec![a.clone()]
        );
        // Removing the last selected file yields an empty range, not D/B.
        fs::remove_file(&a).unwrap();
        assert_eq!(
            selection_refreshed(vec![c.clone(), a.clone()], || true).unwrap(),
            Vec::<PathBuf>::new()
        );
        // The ordinary whole-folder path still sees newly added files.
        fs::write(&a, [1]).unwrap();
        assert_eq!(
            refreshed(&dir, None, Order::default(), || true).unwrap(),
            vec![a, b, d]
        );
        // A superseded refresh must not publish a stale selection.
        assert!(selection_refreshed(vec![dir.join("D.jpg")], || false).is_none());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn single_file_and_whole_folder_are_folder_scope() {
        let dir =
            std::env::temp_dir().join(format!("neolinks-collection-folder-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("A.jpg");
        let b = dir.join("B.jpg");
        fs::write(&a, [1]).unwrap();
        fs::write(&b, [2]).unwrap();

        let single = collect_changes(vec![a.clone()], Order::default());
        assert!(matches!(
            single.last(),
            Some(Change::Reorder(files, _)) if files == &vec![a.clone(), b.clone()]
        ));
        let folder = collect_changes(vec![dir.clone()], Order::default());
        match &folder[0] {
            Change::Open(files, order, scope) => {
                assert_eq!(files, &vec![a.clone(), b.clone()]);
                assert!(order.is_some());
                assert_eq!(*scope, Scope::Folder);
            }
            _ => panic!("expected folder Open"),
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
