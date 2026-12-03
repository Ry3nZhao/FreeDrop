//! JNI for the keyboard (`app.freedrop.android.ime.ImeEngine` in gen/android): a thin layer over
//! `freedrop_ime::Engine`. Nothing typed is logged.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::RwLock;

use freedrop_ime::{decoder::Key, Engine};
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jfloatArray, jstring};
use jni::JNIEnv;
use serde_json::json;

static ENGINE: RwLock<Option<Engine>> = RwLock::new(None);

/// Candidates sent to the keyboard per key press (the expanded panel shows them all).
const MAX_CANDIDATES: usize = 120;

fn java_string(env: &mut JNIEnv, value: &JString) -> String {
    if value.is_null() {
        return String::new();
    }
    env.get_string(value).map(Into::into).unwrap_or_default()
}

fn new_java_string(env: &mut JNIEnv, value: &str) -> jstring {
    env.new_string(value).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// `letters` with, per key, `c:logp,c:logp;...` alternatives (most likely first). Malformed or
/// missing alternatives fall back to the letters as typed.
fn parse_keys(letters: &str, alts: &str) -> Vec<Key> {
    let per_key: Vec<&str> = if alts.is_empty() { Vec::new() } else { alts.split(';').collect() };
    letters
        .bytes()
        .enumerate()
        .map(|(i, c)| {
            let mut key = Key::exact(c);
            if let Some(spec) = per_key.get(i) {
                let parsed: Vec<(u8, f32)> = spec
                    .split(',')
                    .filter_map(|a| {
                        let (ch, p) = a.split_once(':')?;
                        let ch = *ch.as_bytes().first()?;
                        Some((ch, p.parse::<f32>().ok()?))
                    })
                    .collect();
                if parsed.first().map(|a| a.0) == Some(c) {
                    key.alts = parsed;
                }
            }
            key
        })
        .collect()
}

fn with_engine<T>(f: impl FnOnce(&Engine) -> T) -> Option<T> {
    let guard = ENGINE.read().ok()?;
    let engine = guard.as_ref()?;
    catch_unwind(AssertUnwindSafe(|| f(engine))).ok()
}

fn with_engine_mut<T>(f: impl FnOnce(&mut Engine) -> T) -> Option<T> {
    let mut guard = ENGINE.write().ok()?;
    let engine = guard.as_mut()?;
    catch_unwind(AssertUnwindSafe(|| f(engine))).ok()
}

/// `ImeEngine.open(dict: String, user: String): String` - "" or why the dictionary did not open.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_open<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    dict: JString<'l>,
    user: JString<'l>,
) -> jstring {
    let dict = java_string(&mut env, &dict);
    let user = java_string(&mut env, &user);
    let result = catch_unwind(AssertUnwindSafe(|| {
        Engine::open(Path::new(&dict), (!user.is_empty()).then(|| Path::new(&user)))
    }));
    let message = match result {
        Ok(Ok(engine)) => {
            if let Ok(mut g) = ENGINE.write() {
                // Keep what was learned since the last save.
                if let Some(old) = g.as_mut() {
                    let _ = old.save();
                }
                *g = Some(engine);
            }
            String::new()
        }
        Ok(Err(e)) => e.to_string(),
        Err(_) => "panic while opening the dictionary".to_string(),
    };
    new_java_string(&mut env, &message)
}

fn letters_json(p: &[f32; 26]) -> Vec<f64> {
    p.iter().map(|v| ((*v as f64) * 1e5).round() / 1e5).collect()
}

/// `ImeEngine.decode(letters: String, alts: String): String` - JSON:
/// `{"preedit", "corrected", "cands": [{"t", "n", "r", "c", "u"}], "next": [26]}`.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_decode<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    letters: JString<'l>,
    alts: JString<'l>,
) -> jstring {
    let letters = java_string(&mut env, &letters);
    let alts = java_string(&mut env, &alts);
    let out = with_engine(|engine| {
        let keys = parse_keys(&letters, &alts);
        let d = engine.decode(&keys);
        let next = engine.next_letters(letters.as_bytes());
        let cands: Vec<_> = d
            .candidates
            .iter()
            .take(MAX_CANDIDATES)
            .map(|c| {
                json!({
                    "t": c.text,
                    "n": c.consumed,
                    "r": engine.format_reading(&c.reading),
                    "c": c.corrected,
                    "u": c.user,
                })
            })
            .collect();
        json!({
            "preedit": d.preedit,
            "corrected": d.corrected_input,
            "cands": cands,
            "next": letters_json(&next),
        })
        .to_string()
    })
    .unwrap_or_default();
    new_java_string(&mut env, &out)
}

/// `ImeEngine.nextLetters(letters: String): FloatArray` - probability of each of a..z next.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_nextLetters<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    letters: JString<'l>,
) -> jfloatArray {
    let letters = java_string(&mut env, &letters);
    let p = with_engine(|e| e.next_letters(letters.as_bytes())).unwrap_or([1.0 / 26.0; 26]);
    match env.new_float_array(26) {
        Ok(arr) => {
            let _ = env.set_float_array_region(&arr, 0, &p);
            arr.into_raw()
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// `ImeEngine.predict(prev: String): String` - JSON array of words likely to follow `prev`.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_predict<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    prev: JString<'l>,
) -> jstring {
    let prev = java_string(&mut env, &prev);
    let out = with_engine(|e| json!(e.predict(&prev, 24)).to_string()).unwrap_or_else(|| "[]".into());
    new_java_string(&mut env, &out)
}

/// `ImeEngine.learn(text: String, reading: String)`
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_learn<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    text: JString<'l>,
    reading: JString<'l>,
) {
    let text = java_string(&mut env, &text);
    let reading = java_string(&mut env, &reading);
    with_engine_mut(|e| e.learn(&text, &reading));
}

/// `ImeEngine.learnPair(a: String, b: String)`
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_learnPair<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    a: JString<'l>,
    b: JString<'l>,
) {
    let a = java_string(&mut env, &a);
    let b = java_string(&mut env, &b);
    with_engine_mut(|e| e.learn_pair(&a, &b));
}

/// `ImeEngine.setLearning(on: Boolean)`
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_setLearning<'l>(
    _env: JNIEnv<'l>,
    _class: JClass<'l>,
    on: jboolean,
) {
    with_engine_mut(|e| e.set_learning(on != 0));
}

/// `ImeEngine.clearLearned(): String` - "" or the error.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_clearLearned<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
) -> jstring {
    let r = with_engine_mut(|e| e.clear_learned().map_err(|e| e.to_string()));
    let msg = match r {
        Some(Ok(())) | None => String::new(),
        Some(Err(e)) => e,
    };
    new_java_string(&mut env, &msg)
}

/// `ImeEngine.save()` - writes the learned words if they changed.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_ime_ImeEngine_save<'l>(_env: JNIEnv<'l>, _class: JClass<'l>) {
    with_engine_mut(|e| {
        let _ = e.save();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_with_alternatives() {
        let k = parse_keys("ni", "n:-0.1,m:-2.5;i:0,o:-1,u:-3");
        assert_eq!(k[0].alts, vec![(b'n', -0.1), (b'm', -2.5)]);
        assert_eq!(k[1].alts.len(), 3);
        // Mismatch with the letters: ignored.
        let k = parse_keys("ni", "x:0;i:0");
        assert_eq!(k[0].alts, vec![(b'n', 0.0)]);
        assert_eq!(parse_keys("ab", "").len(), 2);
    }
}
