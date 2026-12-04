//! `libfreedrop_ime.so`: the JNI entry points of `app.freedrop.android.ime.ImeCore`
//! (docs/IME-BRIDGE.md, section 3). Loaded only by the keyboard's `:ime` process; it holds the
//! pinyin engine and the keyboard core and nothing else (no networking).
//!
//! Every entry point catches panics: the keyboard is then replaced by one that types letters
//! directly, and one line naming the entry point goes to the log (never anything typed).

#![cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(any(target_os = "android", test))]
use freedrop_keyboard::frame;
use freedrop_keyboard::frame::Frame;
use freedrop_keyboard::layout::{Hinge, Rect};
use freedrop_keyboard::{Keyboard, Window};

struct Core {
    kb: Keyboard,
    config_dir: PathBuf,
    data_dir: PathBuf,
    lang: String,
    /// The last frame handed out; the shell reads it before its next call.
    out: Vec<u8>,
}

static CORE: Mutex<Option<Core>> = Mutex::new(None);

fn log(msg: &str) {
    #[cfg(target_os = "android")]
    {
        unsafe extern "C" {
            fn __android_log_write(prio: i32, tag: *const u8, text: *const u8) -> i32;
        }
        let text = format!("{msg}\0");
        // SAFETY: both strings are NUL terminated and live across the call.
        unsafe {
            __android_log_write(6, c"FreeDropIme".as_ptr().cast(), text.as_ptr());
        }
    }
    #[cfg(not(target_os = "android"))]
    eprintln!("FreeDropIme: {msg}");
}

/// Runs `f` on the keyboard. A panic replaces the keyboard by a degraded one; the result is then
/// `fallback(new keyboard)`.
fn with_core<T>(
    name: &str,
    f: impl FnOnce(&mut Core) -> T,
    fallback: impl FnOnce(&mut Core) -> T,
) -> Option<T> {
    let mut guard = CORE.lock().unwrap_or_else(|e| e.into_inner());
    let core = guard.as_mut()?;
    match catch_unwind(AssertUnwindSafe(|| f(core))) {
        Ok(v) => Some(v),
        Err(_) => {
            log(&format!(
                "the keyboard core failed in {name}; typing letters directly from now on"
            ));
            let window = catch_unwind(AssertUnwindSafe(|| core.kb.window_info()))
                .ok()
                .flatten();
            core.kb = Keyboard::degraded(&core.config_dir, &core.data_dir, &core.lang, window);
            catch_unwind(AssertUnwindSafe(|| fallback(core))).ok()
        }
    }
}

/// Runs an event that yields a frame; keeps the encoded frame in the core and returns its bytes'
/// address and length.
fn event(name: &str, f: impl FnOnce(&mut Keyboard) -> Frame) -> Option<(*mut u8, usize)> {
    with_core(
        name,
        |c| {
            c.out = f(&mut c.kb).encode();
            (c.out.as_mut_ptr(), c.out.len())
        },
        |c| {
            c.out = c.kb.refresh().encode();
            (c.out.as_mut_ptr(), c.out.len())
        },
    )
}

// ---------------------------------------------------------------------------- pure functions
// (also used by the desktop tests below)

pub fn init(config_dir: &str, data_dir: &str, lang: &str) -> String {
    let result = catch_unwind(|| {
        let config_dir = PathBuf::from(config_dir);
        let data_dir = PathBuf::from(data_dir);
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            return Err(format!("{}: {e}", data_dir.display()));
        }
        let kb = Keyboard::new(&config_dir, &data_dir, lang);
        Ok(Core {
            kb,
            config_dir,
            data_dir,
            lang: lang.to_string(),
            out: Vec::new(),
        })
    });
    match result {
        Ok(Ok(core)) => {
            *CORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(core);
            String::new()
        }
        Ok(Err(e)) => e,
        Err(_) => "the keyboard core failed to start".into(),
    }
}

pub fn layers() -> String {
    with_core(
        "layers",
        |c| c.kb.wanted_layers().join("\n"),
        |_| String::new(),
    )
    .unwrap_or_default()
}

/// Opens the layers outside the lock (mapping is quick, but reading the learned words is not
/// free), then installs them.
pub fn open_dictionary(paths: &str) -> String {
    let paths: Vec<&Path> = paths
        .lines()
        .filter(|l| !l.is_empty())
        .map(Path::new)
        .collect();
    let opened = catch_unwind(|| engine::open_layers(&paths));
    let layers = match opened {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => {
            with_core("open", |c| c.kb.dictionary_failed(), |_| ());
            return e.to_string();
        }
        Err(_) => return "the dictionary could not be read".into(),
    };
    with_core(
        "open",
        |c| match c.kb.install(layers) {
            Ok(()) => String::new(),
            Err(e) => {
                c.kb.dictionary_failed();
                e.to_string()
            }
        },
        |_| "the dictionary could not be installed".into(),
    )
    .unwrap_or_else(|| "the keyboard core is not running".into())
}

pub fn save() {
    with_core(
        "save",
        |c| {
            if let Err(e) = c.kb.save() {
                log(&format!("saving failed: {e}"));
            }
        },
        |_| (),
    );
}

#[allow(clippy::too_many_arguments)]
pub fn window(
    w: i32,
    h: i32,
    density: f32,
    font_scale: f32,
    inset_l: i32,
    inset_r: i32,
    inset_b: i32,
    hinge: [i32; 4],
    hinge_flags: i32,
    night: bool,
    corner_radius: i32,
) -> Window {
    Window {
        width: w as f32,
        height: h as f32,
        density: if density > 0.0 { density } else { 1.0 },
        font_scale: if font_scale > 0.0 { font_scale } else { 1.0 },
        inset_left: inset_l.max(0) as f32,
        inset_right: inset_r.max(0) as f32,
        inset_bottom: inset_b.max(0) as f32,
        hinge: (hinge_flags & 1 != 0).then(|| Hinge {
            rect: Rect::new(
                hinge[0] as f32,
                hinge[1] as f32,
                hinge[2] as f32,
                hinge[3] as f32,
            ),
            vertical: hinge_flags & 2 != 0,
            half_opened: hinge_flags & 4 != 0,
            separating: hinge_flags & 8 != 0,
        }),
        night,
        corner_radius: corner_radius.max(0) as f32,
    }
}

// ---------------------------------------------------------------------------- JNI

#[cfg(target_os = "android")]
mod jni_entry {
    use super::*;
    use jni::objects::{JClass, JObject, JString};
    use jni::sys::{jboolean, jfloat, jint, jlong};
    use jni::{Env, EnvUnowned, Outcome};

    type R<T> = jni::errors::Result<T>;

    fn string(env: &Env, s: &JString) -> R<String> {
        if s.is_null() {
            return Ok(String::new());
        }
        s.try_to_string(env)
    }

    fn obj<'l>(o: jni::EnvOutcome<'l, JObject<'l>, jni::errors::Error>) -> JObject<'l> {
        match o.into_outcome() {
            Outcome::Ok(v) => v,
            _ => JObject::null(),
        }
    }

    fn buffer<'l>(env: &mut Env<'l>, out: Option<(*mut u8, usize)>) -> R<JObject<'l>> {
        match out {
            Some((ptr, len)) if len > 0 => {
                // SAFETY: the bytes live in the core until its next call; the shell reads the
                // buffer before calling again (docs/IME-BRIDGE.md, section 3).
                let b = unsafe { env.new_direct_byte_buffer(ptr, len)? };
                Ok(JObject::from(b))
            }
            _ => Ok(JObject::null()),
        }
    }

    fn text<'l>(env: &mut Env<'l>, s: String) -> R<JObject<'l>> {
        Ok(JObject::from(env.new_string(s)?))
    }

    macro_rules! frame_fn {
        ($name:ident ( $($arg:ident : $ty:ty),* ) => |$kb:ident| $body:expr) => {
            #[unsafe(no_mangle)]
            pub extern "system" fn $name<'l>(mut unowned: EnvUnowned<'l>, _class: JClass<'l>, $($arg: $ty),*) -> JObject<'l> {
                obj(unowned.with_env(|env| -> R<JObject<'l>> {
                    let out = event(stringify!($name), |$kb| $body);
                    buffer(env, out)
                }))
            }
        };
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_version<'l>(
        _e: EnvUnowned<'l>,
        _c: JClass<'l>,
    ) -> jint {
        frame::VERSION as jint
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_init<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
        config_dir: JString<'l>,
        data_dir: JString<'l>,
        lang: JString<'l>,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let r = init(
                &string(env, &config_dir)?,
                &string(env, &data_dir)?,
                &string(env, &lang)?,
            );
            text(env, r)
        }))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_layers<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> { text(env, layers()) }))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_openDictionary<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
        paths: JString<'l>,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let p = string(env, &paths)?;
            text(env, open_dictionary(&p))
        }))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_save<'l>(
        _e: EnvUnowned<'l>,
        _c: JClass<'l>,
    ) {
        save();
    }

    frame_fn!(Java_app_freedrop_android_ime_ImeCore_refresh() => |kb| kb.refresh());

    #[unsafe(no_mangle)]
    #[allow(clippy::too_many_arguments)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_window<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
        w: jint,
        h: jint,
        density: jfloat,
        font_scale: jfloat,
        inset_l: jint,
        inset_r: jint,
        inset_b: jint,
        hl: jint,
        ht: jint,
        hr: jint,
        hb: jint,
        hinge_flags: jint,
        night: jboolean,
        corner_radius: jint,
    ) -> JObject<'l> {
        let win = window(
            w,
            h,
            density,
            font_scale,
            inset_l,
            inset_r,
            inset_b,
            [hl, ht, hr, hb],
            hinge_flags,
            night,
            corner_radius,
        );
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let out = event("window", |kb| kb.window(win));
            buffer(env, out)
        }))
    }

    frame_fn!(Java_app_freedrop_android_ime_ImeCore_startInput(input_type: jint, ime_options: jint, restarting: jboolean)
        => |kb| kb.start_input(input_type as u32, ime_options as u32, restarting));
    frame_fn!(Java_app_freedrop_android_ime_ImeCore_finishInput() => |kb| kb.finish_input());
    frame_fn!(Java_app_freedrop_android_ime_ImeCore_selection(os: jint, oe: jint, ns: jint, ne: jint, cs: jint, ce: jint)
        => |kb| kb.selection(os, oe, ns, ne, cs, ce));
    frame_fn!(Java_app_freedrop_android_ime_ImeCore_touch(action: jint, pointer: jint, x: jfloat, y: jfloat, raw_x: jfloat, raw_y: jfloat, time: jlong)
        => |kb| kb.touch_event(action, pointer, x, y, raw_x, raw_y, time));
    frame_fn!(Java_app_freedrop_android_ime_ImeCore_tick(time: jlong) => |kb| kb.tick(time));
    frame_fn!(Java_app_freedrop_android_ime_ImeCore_bar(kind: jint, index: jint) => |kb| kb.bar(kind, index));
    frame_fn!(Java_app_freedrop_android_ime_ImeCore_nodeClick(id: jint) => |kb| kb.node_click(id));

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_answer<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
        query: jint,
        answer: JString<'l>,
        flag: jboolean,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let a = if answer.is_null() {
                None
            } else {
                Some(string(env, &answer)?)
            };
            let out = event("answer", |kb| kb.answer(query, a.as_deref(), flag));
            buffer(env, out)
        }))
    }

    /// A text from another device that FreeDrop put on the clipboard (memory only).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_clipSynced<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
        text: JString<'l>,
        time: jlong,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let t = string(env, &text)?;
            let out = event("clipSynced", |kb| kb.clip_synced(&t, time));
            buffer(env, out)
        }))
    }

    /// Voice input progress: 0 listening, 1 partial text, 2 final text, 3 ended.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_voice<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
        state: jint,
        text: JString<'l>,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let t = if text.is_null() {
                None
            } else {
                Some(string(env, &text)?)
            };
            let out = event("voice", |kb| kb.voice(state, t.as_deref()));
            buffer(env, out)
        }))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_app_freedrop_android_ime_ImeCore_nodes<'l>(
        mut unowned: EnvUnowned<'l>,
        _c: JClass<'l>,
    ) -> JObject<'l> {
        obj(unowned.with_env(|env| -> R<JObject<'l>> {
            let out = with_core(
                "nodes",
                |c| {
                    c.out = frame::encode_nodes(&c.kb.nodes());
                    (c.out.as_mut_ptr(), c.out.len())
                },
                |c| {
                    c.out = frame::encode_nodes(&[]);
                    (c.out.as_mut_ptr(), c.out.len())
                },
            );
            buffer(env, out)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_event_and_degrade() {
        let d = std::env::temp_dir().join(format!("fdime-jni-{}", std::process::id()));
        let d = d.to_str().unwrap();
        assert_eq!(init(d, d, "zh"), "");
        assert_eq!(layers(), "base.lex\next.lex");
        let w = window(1080, 2400, 3.0, 1.0, 0, 0, 0, [0; 4], 0, false, 0);
        let (ptr, len) = event("window", |kb| kb.window(w)).unwrap();
        // SAFETY: the bytes stay in the core until the next call.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
        let f = Frame::parse(&bytes).unwrap();
        assert!(
            f.actions
                .contains(&freedrop_keyboard::Action::LoadDictionary)
        );
        // A panic inside an event leaves a working, degraded keyboard.
        let (ptr, len) = event("test", |_| panic!("boom")).unwrap();
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
        let f = Frame::parse(&bytes).unwrap();
        assert!(f.flags & frame::F_DEGRADED != 0);
        assert!(!f.ops.is_empty());
        assert!(!open_dictionary("/nonexistent/base.lex").is_empty());
    }
}
