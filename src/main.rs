//! app_image_icons — minimal AppImage desktop integration daemon.
//!
//! Watches exactly one directory (`~/Applications`) through inotify and keeps
//! `.desktop` entries and icons in sync. No polling, no dependencies, no FUSE,
//! no scanning of the rest of the filesystem.

use std::env;
use std::ffi::CString;
use std::fs;
use std::io::{self, Read};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SERVICE: &str = "app-image-icons.service";
const MARK: &str = "X-AppImage-Icons-Managed=true";
const PNG_SUBDIR: &str = "256x256/apps";
const SVG_SUBDIR: &str = "scalable/apps";

// inotify(7)
const IN_CLOSE_WRITE: u32 = 0x0000_0008;
const IN_MOVED_FROM: u32 = 0x0000_0040;
const IN_MOVED_TO: u32 = 0x0000_0080;
const IN_DELETE: u32 = 0x0000_0200;
const IN_Q_OVERFLOW: u32 = 0x0000_4000;
const IN_IGNORED: u32 = 0x0000_8000;
const IN_CLOEXEC: i32 = 0o2_000_000;

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, pathname: *const i8, mask: u32) -> i32;
}

fn main() {
    match env::args().nth(1).as_deref() {
        Some("install") => cmd_install(),
        Some("remove") => cmd_remove(),
        Some("daemon") => cmd_daemon(),
        Some("-h") | Some("--help") | Some("help") => usage(),
        None => usage(),
        Some(other) => {
            eprintln!("app_image_icons: unknown argument `{other}`\n");
            usage();
            std::process::exit(2);
        }
    }
}

fn usage() {
    println!(
        "app_image_icons {version} — AppImage icons for ~/Applications

Usage:
  app_image_icons install   install the systemd user service and start it
  app_image_icons remove    stop and remove the service and all its entries
  app_image_icons daemon    run the daemon (normally started by systemd)

The daemon watches ~/Applications via inotify: a new AppImage gets a menu
entry and an icon, a removed one loses both. No polling.
",
        version = env!("CARGO_PKG_VERSION")
    );
}

// ---------- paths ----------

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

fn apps_dir() -> PathBuf {
    home().join("Applications")
}

fn data_dir() -> PathBuf {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
}

fn config_dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
}

fn desktop_dir() -> PathBuf {
    data_dir().join("applications")
}

fn hicolor() -> PathBuf {
    data_dir().join("icons/hicolor")
}

fn unit_path() -> PathBuf {
    config_dir().join("systemd/user").join(SERVICE)
}

// ---------- modes ----------

fn cmd_install() {
    let exe = match env::current_exe().and_then(|p| p.canonicalize()) {
        Ok(p) => p,
        Err(e) => die(&e),
    };
    let unit = format!(
        "[Unit]\n\
         Description=AppImage icon daemon (watches ~/Applications)\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={} daemon\n\
         Restart=always\n\
         RestartSec=2\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        quote(&exe)
    );
    if let Some(dir) = unit_path().parent() {
        if let Err(e) = fs::create_dir_all(dir) {
            die(&e);
        }
    }
    if let Err(e) = fs::write(unit_path(), unit) {
        die(&e);
    }
    systemctl(&["daemon-reload"]);
    systemctl(&["enable", SERVICE]);
    // `enable --now` is a no-op on an already running unit, so an upgrade would
    // keep the old process alive. Restart explicitly: it starts an inactive
    // unit too, and makes an upgrade take effect immediately.
    systemctl(&["restart", SERVICE]);
    println!(
        "installed: {} (enabled, running {})",
        unit_path().display(),
        exe.display()
    );
}

fn cmd_remove() {
    if unit_path().exists() {
        systemctl(&["disable", "--now", SERVICE]);
        let _ = fs::remove_file(unit_path());
        systemctl(&["daemon-reload"]);
    }
    if let Err(e) = purge_all() {
        die(&e);
    }
    println!("removed: service, desktop entries and icons");
}

fn cmd_daemon() {
    if let Err(e) = daemon_loop() {
        die(&e);
    }
}

fn systemctl(args: &[&str]) {
    let status = Command::new("systemctl").arg("--user").args(args).status();
    if !matches!(status, Ok(s) if s.success()) {
        eprintln!("app_image_icons: systemctl --user {}", args.join(" "));
    }
}

fn die(e: &io::Error) -> ! {
    eprintln!("app_image_icons: {e}");
    std::process::exit(1);
}

// ---------- daemon ----------

fn daemon_loop() -> io::Result<()> {
    fs::create_dir_all(apps_dir())?;
    fs::create_dir_all(desktop_dir())?;
    sync_all()?;

    let dir = apps_dir();
    let c = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad path"))?;
    let mask = IN_CLOSE_WRITE | IN_MOVED_TO | IN_MOVED_FROM | IN_DELETE;
    let fd = unsafe { inotify_init1(IN_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { inotify_add_watch(fd, c.as_ptr(), mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut f = unsafe { fs::File::from_raw_fd(fd) };

    let mut buf = [0u8; 4096];
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let mut off = 0usize;
        while off + 16 <= n {
            let mask = u32::from_ne_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
            let len =
                u32::from_ne_bytes([buf[off + 12], buf[off + 13], buf[off + 14], buf[off + 15]])
                    as usize;
            let name_start = off + 16;
            off = name_start + len;
            if off > n {
                break;
            }
            if mask & IN_Q_OVERFLOW != 0 {
                let _ = sync_all();
                continue;
            }
            // inotify watch died (directory removed or unmounted): let systemd restart us
            if mask & IN_IGNORED != 0 {
                return Ok(());
            }
            let raw = &buf[name_start..name_start + len];
            let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
            if end == 0 {
                continue;
            }
            let name = String::from_utf8_lossy(&raw[..end]).to_string();
            let path = apps_dir().join(&name);

            if mask & (IN_DELETE | IN_MOVED_FROM) != 0 {
                if let Err(e) = forget(&path) {
                    eprintln!("app_image_icons: forget {}: {e}", path.display());
                }
            } else if mask & (IN_CLOSE_WRITE | IN_MOVED_TO) != 0 && is_appimage(&path) {
                if let Err(e) = integrate(&path) {
                    eprintln!("app_image_icons: integrate {}: {e}", path.display());
                }
            }
        }
    }
}

fn sync_all() -> io::Result<()> {
    reconcile()?;
    let Ok(rd) = fs::read_dir(apps_dir()) else {
        return Ok(());
    };
    for e in rd.flatten() {
        let p = e.path();
        if is_appimage(&p) {
            if let Err(e) = integrate(&p) {
                eprintln!("app_image_icons: integrate {}: {e}", p.display());
            }
        }
    }
    Ok(())
}

// ---------- integration ----------

fn is_appimage(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 11];
    if f.read_exact(&mut buf).is_err() {
        return false;
    }
    &buf[8..10] == b"AI" && (buf[10] == 1 || buf[10] == 2)
}

fn integrate(path: &Path) -> io::Result<()> {
    make_executable(path);
    let (info, icon) = read_payload(path);
    let slug = choose_slug(path);
    let icon_name = icon.and_then(|(data, kind)| install_icon(&slug, &data, kind));
    if icon_name.is_some() {
        refresh_icon_cache();
    }
    write_desktop(path, &info, &slug, icon_name.as_deref())
}

/// GTK trusts `icon-theme.cache` and validates it against the theme root mtime
/// only, so an icon dropped into a subdirectory stays invisible until the cache
/// is regenerated. Without this the menu shows the generic gear.
fn refresh_icon_cache() {
    let dir = hicolor();
    if !dir.join("icon-theme.cache").exists() {
        return;
    }
    let _ = Command::new("gtk-update-icon-cache")
        .args(["-q", "-f", "-t"])
        .arg(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn make_executable(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perm = meta.permissions();
        if perm.mode() & 0o111 == 0 {
            perm.set_mode(perm.mode() | 0o755);
            let _ = fs::set_permissions(path, perm);
        }
    }
}

#[derive(Default)]
struct Info {
    name: String,
    comment: Option<String>,
    categories: Option<String>,
    wm_class: Option<String>,
    terminal: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Png,
    Svg,
    Other,
}

fn read_payload(appimage: &Path) -> (Info, Option<(Vec<u8>, Kind)>) {
    let tmp = env::temp_dir().join(format!("app-image-icons-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    if fs::create_dir_all(&tmp).is_err() {
        return (Info::default(), None);
    }
    let root = tmp.join("squashfs-root");

    let mut info = Info::default();
    for pattern in ["*.desktop", "usr/share/applications/*.desktop"] {
        if !extract(appimage, pattern, &tmp) {
            continue;
        }
        if let Some(found) = find_desktop(appimage, &tmp, &root) {
            if let Ok(text) = fs::read_to_string(found) {
                info = parse_desktop(&text);
                break;
            }
        }
    }
    let icon = read_diricon(appimage, &tmp);
    let _ = fs::remove_dir_all(&tmp);
    (info, icon)
}

fn find_desktop(appimage: &Path, tmp: &Path, root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in [root.to_path_buf(), root.join("usr/share/applications")] {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) == Some("desktop") {
                    candidates.push(p);
                }
            }
        }
    }
    candidates.sort();
    candidates
        .into_iter()
        .find_map(|p| follow_links(appimage, tmp, root, p))
}

/// AppImages often ship top-level `.desktop` / `.DirIcon` as symlinks into the
/// AppDir. Follow them by extracting every target we step through.
fn follow_links(appimage: &Path, tmp: &Path, root: &Path, path: PathBuf) -> Option<PathBuf> {
    let mut path = path;
    for _ in 0..3 {
        if !fs::symlink_metadata(&path).ok()?.file_type().is_symlink() {
            return Some(path);
        }
        let target = fs::read_link(&path).ok()?;
        let abs = if target.is_absolute() {
            target
        } else {
            path.parent()?.join(target)
        };
        let rel = abs.strip_prefix(root).ok()?;
        if !extract(appimage, rel.to_str()?, tmp) {
            return None;
        }
        path = abs;
    }
    None
}

fn extract(appimage: &Path, pattern: &str, dir: &Path) -> bool {
    Command::new(appimage)
        .arg("--appimage-extract")
        .arg(pattern)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn read_diricon(appimage: &Path, tmp: &Path) -> Option<(Vec<u8>, Kind)> {
    let root = tmp.join("squashfs-root");
    if !extract(appimage, ".DirIcon", tmp) {
        return None;
    }
    let path = follow_links(appimage, tmp, &root, root.join(".DirIcon"))?;
    let data = fs::read(&path).ok()?;
    let kind = detect_kind(&data);
    if kind == Kind::Other {
        None
    } else {
        Some((data, kind))
    }
}

fn detect_kind(data: &[u8]) -> Kind {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Kind::Png;
    }
    let head = &data[..data.len().min(256)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    if text.contains("<svg") || text.contains("<?xml") {
        Kind::Svg
    } else {
        Kind::Other
    }
}

fn install_icon(slug: &str, data: &[u8], kind: Kind) -> Option<String> {
    let (subdir, ext) = match kind {
        Kind::Png => (PNG_SUBDIR, "png"),
        Kind::Svg => (SVG_SUBDIR, "svg"),
        Kind::Other => return None,
    };
    let dir = hicolor().join(subdir);
    fs::create_dir_all(&dir).ok()?;
    ensure_theme_dir(subdir).ok()?;
    fs::write(dir.join(format!("{slug}.{ext}")), data).ok()?;
    Some(slug.to_string())
}

fn ensure_theme_dir(spec: &str) -> io::Result<()> {
    let file = hicolor().join("index.theme");
    let mut text = fs::read_to_string(&file).unwrap_or_default();
    if text.trim().is_empty() {
        text = "[Icon Theme]\nName=Hicolor\nComment=Fallback icon theme\n".to_string();
    }
    if !text.contains(&format!("[{spec}]")) {
        text.push_str(section_for(spec));
    }
    let listed = text.lines().any(|l| {
        l.strip_prefix("Directories=")
            .map(|v| v.split(',').any(|d| d.trim() == spec))
            .unwrap_or(false)
    });
    if !listed {
        let mut out = String::with_capacity(text.len() + spec.len() + 12);
        let mut done = false;
        for line in text.lines() {
            if !done {
                if let Some(v) = line.strip_prefix("Directories=") {
                    let v = v.trim();
                    if v.is_empty() {
                        out.push_str(&format!("Directories={spec}\n"));
                    } else {
                        out.push_str(&format!("Directories={v},{spec}\n"));
                    }
                    done = true;
                    continue;
                }
            }
            out.push_str(line);
            out.push('\n');
        }
        if !done {
            out.push_str(&format!("Directories={spec}\n"));
        }
        text = out;
    }
    fs::write(&file, text)
}

fn section_for(spec: &str) -> &'static str {
    match spec {
        PNG_SUBDIR => "\n[256x256/apps]\nSize=256\nContext=apps\nType=Fixed\n",
        SVG_SUBDIR => {
            "\n[scalable/apps]\nSize=128\nMinSize=8\nMaxSize=512\nContext=apps\nType=Scalable\n"
        }
        _ => "",
    }
}

fn parse_desktop(text: &str) -> Info {
    let mut info = Info::default();
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("Name=") {
            if info.name.is_empty() {
                info.name = v.trim().to_string();
            }
        } else if let Some(v) = line.strip_prefix("Comment=") {
            if info.comment.is_none() {
                info.comment = Some(v.trim().to_string());
            }
        } else if let Some(v) = line.strip_prefix("Categories=") {
            info.categories = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("StartupWMClass=") {
            info.wm_class = Some(v.trim().to_string());
        } else if line == "Terminal=true" {
            info.terminal = true;
        }
    }
    info
}

fn slug_of(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("appimage");
    let mut out = String::with_capacity(stem.len());
    for ch in stem.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '.' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "appimage".to_string()
    } else {
        trimmed.to_string()
    }
}

fn choose_slug(path: &Path) -> String {
    let base = slug_of(path);
    let mut slug = base.clone();
    for n in 2..100 {
        let file = desktop_dir().join(format!("{slug}.desktop"));
        match fs::read_to_string(&file) {
            Err(_) => return slug,
            Ok(text) => {
                let same = text
                    .lines()
                    .find_map(|l| l.strip_prefix("X-AppImage-Path="))
                    .map(|v| Path::new(v.trim()) == path)
                    .unwrap_or(false);
                if same {
                    return slug;
                }
            }
        }
        slug = format!("{base}-{n}");
    }
    base
}

fn write_desktop(path: &Path, info: &Info, slug: &str, icon: Option<&str>) -> io::Result<()> {
    let mut text = String::with_capacity(512);
    text.push_str("[Desktop Entry]\nType=Application\n");
    let name = if info.name.is_empty() {
        slug.to_string()
    } else {
        info.name.clone()
    };
    text.push_str(&format!("Name={name}\n"));
    if let Some(c) = &info.comment {
        text.push_str(&format!("Comment={c}\n"));
    }
    text.push_str(&format!("Exec={}\n", quote(path)));
    text.push_str(&format!("TryExec={}\n", path.display()));
    if let Some(i) = icon {
        text.push_str(&format!("Icon={i}\n"));
    }
    text.push_str(&format!("Terminal={}\n", info.terminal));
    if let Some(c) = &info.categories {
        text.push_str(&format!("Categories={c}\n"));
    }
    if let Some(w) = &info.wm_class {
        text.push_str(&format!("StartupWMClass={w}\n"));
    }
    text.push_str(&format!("X-AppImage-Path={}\n", path.display()));
    text.push_str(MARK);
    text.push('\n');

    fs::create_dir_all(desktop_dir())?;
    let file = desktop_dir().join(format!("{slug}.desktop"));
    fs::write(&file, text)?;
    let mut perm = fs::metadata(&file)?.permissions();
    perm.set_mode(0o644);
    fs::set_permissions(&file, perm)?;
    Ok(())
}

fn quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.contains([' ', '"', '\\']) {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.into_owned()
    }
}

// ---------- cleanup ----------

fn managed() -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(desktop_dir()) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        if text.contains(MARK) {
            out.push((p, text));
        }
    }
    out
}

fn target_of(text: &str) -> Option<PathBuf> {
    text.lines()
        .find_map(|l| l.strip_prefix("X-AppImage-Path="))
        .map(|v| PathBuf::from(v.trim()))
}

fn reconcile() -> io::Result<()> {
    for (file, text) in managed() {
        let alive = target_of(&text).map(|p| p.exists()).unwrap_or(false);
        if !alive {
            drop_entry(&file, &text);
        }
    }
    Ok(())
}

fn forget(path: &Path) -> io::Result<()> {
    for (file, text) in managed() {
        if target_of(&text).as_deref() == Some(path) {
            drop_entry(&file, &text);
        }
    }
    Ok(())
}

fn drop_entry(file: &Path, text: &str) {
    let mut icon_gone = false;
    if let Some(icon) = text.lines().find_map(|l| l.strip_prefix("Icon=")) {
        let icon = icon.trim();
        icon_gone |=
            fs::remove_file(hicolor().join(PNG_SUBDIR).join(format!("{icon}.png"))).is_ok();
        icon_gone |=
            fs::remove_file(hicolor().join(SVG_SUBDIR).join(format!("{icon}.svg"))).is_ok();
    }
    let _ = fs::remove_file(file);
    if icon_gone {
        refresh_icon_cache();
    }
}

fn purge_all() -> io::Result<()> {
    for (file, text) in managed() {
        drop_entry(&file, &text);
    }
    Ok(())
}
