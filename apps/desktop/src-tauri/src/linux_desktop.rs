//! Linux: lets the desktop find FreeDrop's desktop entry, which is where a Wayland compositor
//! gets the window icon from.
//!
//! GTK 3 cannot give a Wayland window an icon. The compositor takes the window's app id, looks for
//! a desktop entry of that name (`<app id>.desktop`) and shows that entry's icon; KDE does not fall
//! back to `StartupWMClass`. Two things go wrong without this module:
//!
//! - GTK uses the program name as the app id, which defaults to the binary name
//!   (`freedrop-desktop`), but the packages install `FreeDrop.desktop` (the bundler names it after
//!   the product). [`init`] sets the program name to [`APP_ID`], so the two match. The same name
//!   becomes the X11 `WM_CLASS`, which is why the bundle's desktop template says
//!   `StartupWMClass=FreeDrop` (`linux/main.desktop`).
//! - A downloaded AppImage installs no desktop entry at all. When FreeDrop runs from one
//!   (`$APPIMAGE` is set), it writes its own entry and icons into the user's data directory, unless
//!   a package already installed one.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Wayland app id and X11 `WM_CLASS`: the name of the bundle's desktop entry without `.desktop`.
pub const APP_ID: &str = "FreeDrop";
/// Icon name, as the bundle installs it (the bundler uses the binary name).
const ICON_NAME: &str = "freedrop-desktop";
/// Marks an entry FreeDrop wrote, so it only ever replaces its own.
const MARKER: &str = "X-FreeDrop-AppImage=true";

/// Icons for the AppImage entry: hicolor size directory and PNG.
const ICONS: [(&str, &[u8]); 3] = [
    ("32x32", include_bytes!("../icons/32x32.png")),
    ("128x128", include_bytes!("../icons/128x128.png")),
    ("256x256", include_bytes!("../icons/128x128@2x.png")),
];

/// Call before Tauri starts GTK.
pub fn init() {
    glib::set_prgname(Some(APP_ID));

    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        if let Err(e) = integrate_appimage(Path::new(&appimage)) {
            eprintln!("freedrop: could not add a desktop entry for the AppImage: {e}");
        }
    }
}

fn integrate_appimage(appimage: &Path) -> io::Result<()> {
    if !appimage.is_absolute() {
        return Err(io::Error::other("$APPIMAGE is not an absolute path"));
    }
    let Some(data_home) = data_home() else {
        return Err(io::Error::other("no $XDG_DATA_HOME or $HOME"));
    };
    let entry_name = format!("{APP_ID}.desktop");

    // An installed package already provides the entry and icon; a second entry would only show
    // up twice in the menu. The AppImage's own directory is on $XDG_DATA_DIRS too: skip it.
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    let installed = system_data_dirs()
        .into_iter()
        .filter(|dir| {
            appdir
                .as_ref()
                .is_none_or(|appdir| !dir.starts_with(appdir))
        })
        .any(|dir| dir.join("applications").join(&entry_name).is_file());
    if installed {
        return Ok(());
    }

    let entry_path = data_home.join("applications").join(&entry_name);
    let entry = desktop_entry(appimage)?;
    match fs::read_to_string(&entry_path) {
        Ok(old) if old == entry => return Ok(()),
        // The user's own entry: leave it alone.
        Ok(old) if !old.lines().any(|line| line == MARKER) => return Ok(()),
        _ => {}
    }

    for (size, png) in ICONS {
        let dir = data_home.join("icons/hicolor").join(size).join("apps");
        write_if_changed(&dir, &format!("{ICON_NAME}.png"), png)?;
    }
    write_if_changed(
        &data_home.join("applications"),
        &entry_name,
        entry.as_bytes(),
    )
}

fn data_home() -> Option<PathBuf> {
    absolute(std::env::var_os("XDG_DATA_HOME"))
        .or_else(|| absolute(std::env::var_os("HOME")).map(|home| home.join(".local/share")))
}

fn system_data_dirs() -> Vec<PathBuf> {
    let dirs = std::env::var_os("XDG_DATA_DIRS").filter(|dirs| !dirs.is_empty());
    let dirs = dirs
        .as_deref()
        .unwrap_or(OsStr::new("/usr/local/share:/usr/share"));
    std::env::split_paths(dirs)
        .filter(|dir| dir.is_absolute())
        .collect()
}

fn absolute(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// Writes through a temporary file, so the desktop never reads half a file.
fn write_if_changed(dir: &Path, name: &str, contents: &[u8]) -> io::Result<()> {
    let path = dir.join(name);
    if fs::read(&path).is_ok_and(|old| old == contents) {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.tmp"));
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, &path)
}

/// The entry for an AppImage at `appimage`. `TryExec` hides it once the file is gone.
fn desktop_entry(appimage: &Path) -> io::Result<String> {
    let path = appimage
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(|| {
            io::Error::other("the AppImage path cannot be written in a desktop entry")
        })?;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=FreeDrop\n\
         Comment=Send files and share the clipboard with nearby devices\n\
         TryExec={try_exec}\n\
         Exec={exec}\n\
         Icon={ICON_NAME}\n\
         StartupWMClass={APP_ID}\n\
         Categories=Network;FileTransfer;\n\
         Terminal=false\n\
         {MARKER}\n",
        try_exec = escape_string(path),
        exec = escape_string(&quote_exec_arg(path)),
    ))
}

/// Quotes one argument of an `Exec` key. Inside double quotes, `"`, `` ` ``, `$` and `\` take a
/// backslash; `%` is doubled because it starts a field code.
fn quote_exec_arg(arg: &str) -> String {
    let mut quoted = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// Escapes a string value. Only the backslash needs it once control characters are ruled out.
fn escape_string(value: &str) -> String {
    value.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_for_plain_path() {
        let entry = desktop_entry(Path::new(
            "/home/a/Applications/FreeDrop_0.1.0_amd64.AppImage",
        ))
        .unwrap();
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("\nTryExec=/home/a/Applications/FreeDrop_0.1.0_amd64.AppImage\n"));
        assert!(entry.contains("\nExec=\"/home/a/Applications/FreeDrop_0.1.0_amd64.AppImage\"\n"));
        assert!(entry.contains("\nIcon=freedrop-desktop\n"));
        assert!(entry.contains("\nStartupWMClass=FreeDrop\n"));
        assert!(entry.lines().any(|line| line == MARKER));
    }

    #[test]
    fn exec_quoting() {
        // Quoting rule first, then the string escape doubles every backslash.
        let path = r#"/home/a/My Apps/50% "new"/$x`y`\z.AppImage"#;
        assert_eq!(
            quote_exec_arg(path),
            r#""/home/a/My Apps/50%% \"new\"/\$x\`y\`\\z.AppImage""#
        );
        let entry = desktop_entry(Path::new(path)).unwrap();
        assert!(
            entry.contains(r#"Exec="/home/a/My Apps/50%% \\"new\\"/\\$x\\`y\\`\\\\z.AppImage""#)
        );
        assert!(entry.contains(r#"TryExec=/home/a/My Apps/50% "new"/$x`y`\\z.AppImage"#));
    }

    #[test]
    fn rejects_control_characters() {
        assert!(desktop_entry(Path::new("/tmp/a\nExec=evil")).is_err());
    }

    #[test]
    fn writes_only_on_change() {
        let dir =
            std::env::temp_dir().join(format!("freedrop-desktop-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        write_if_changed(&dir, "a", b"one").unwrap();
        let before = fs::metadata(dir.join("a")).unwrap().modified().unwrap();
        write_if_changed(&dir, "a", b"one").unwrap();
        assert_eq!(
            fs::metadata(dir.join("a")).unwrap().modified().unwrap(),
            before
        );
        write_if_changed(&dir, "a", b"two").unwrap();
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"two");
        assert!(!dir.join(".a.tmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
