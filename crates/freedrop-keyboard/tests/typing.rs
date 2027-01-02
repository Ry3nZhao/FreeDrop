//! The keyboard driven like the shell drives it: window, input field, touches at key centres,
//! timers, query answers. Checks the edits it asks for.

use std::path::PathBuf;

use freedrop_keyboard::frame::{self, Action, Frame};
use freedrop_keyboard::keyboard::{TOUCH_DOWN, TOUCH_MOVE, TOUCH_UP};
use freedrop_keyboard::{Keyboard, Window};

const CHARS: &str = "---\nname: c\n...\n你\tni\t100\n好\thao\t90\n号\thao\t50\n中\tzhong\t80\n国\tguo\t70\n我\two\t95\n们\tmen\t60\n";
const WORDS: &str = "---\nname: w\n...\n你好\tni hao\t80\n中国\tzhong guo\t70\n我们\two men\t60\n";

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fdkb-t-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn phone() -> Window {
    Window {
        width: 1080.0,
        height: 2400.0,
        density: 3.0,
        font_scale: 1.0,
        inset_left: 0.0,
        inset_right: 0.0,
        inset_bottom: 0.0,
        hinge: None,
        night: false,
        corner_radius: 0.0,
    }
}

struct T {
    kb: Keyboard,
    time: i64,
    dir: PathBuf,
}

impl T {
    fn new(name: &str) -> T {
        let d = dir(name);
        let mut c = freedrop_ime::compile::Compiler::new();
        c.add_yaml(CHARS).unwrap();
        c.add_yaml(WORDS).unwrap();
        let (layers, _) = c.build_layers(&[1, 2]).unwrap();
        std::fs::write(d.join("base.lex"), &layers[0]).unwrap();
        std::fs::write(d.join("ext.lex"), &layers[1]).unwrap();
        let mut kb = Keyboard::new(&d, &d, "zh");
        let f = kb.window(phone());
        assert!(f.actions.contains(&Action::LoadDictionary));
        assert_eq!(kb.wanted_layers(), &["base.lex", "ext.lex"]);
        let paths: Vec<PathBuf> = kb.wanted_layers().iter().map(|n| d.join(n)).collect();
        let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
        kb.install(freedrop_ime::open_layers(&refs).unwrap())
            .unwrap();
        kb.refresh();
        T {
            kb,
            time: 1000,
            dir: d,
        }
    }

    fn start(&mut self, input_type: u32, options: u32) -> Frame {
        self.kb.start_input(input_type, options, false)
    }

    fn centre(&self, label: &str) -> (f32, f32) {
        let n = self.kb.nodes();
        let node = n
            .iter()
            .find(|n| n.label == label)
            .unwrap_or_else(|| panic!("no key {label}"));
        (
            (node.rect[0] + node.rect[2]) / 2.0,
            (node.rect[1] + node.rect[3]) / 2.0,
        )
    }

    /// Taps a key; returns the actions of the touch-up frame (and of the touch-down frame).
    fn tap(&mut self, label: &str) -> Vec<Action> {
        let (x, y) = self.centre(label);
        self.time += 120;
        let mut acts = self
            .kb
            .touch_event(TOUCH_DOWN, 0, x, y, x, y, self.time)
            .actions;
        self.time += 60;
        acts.extend(
            self.kb
                .touch_event(TOUCH_UP, 0, x, y, x, y, self.time)
                .actions,
        );
        acts.retain(|a| !matches!(a, Action::Haptic(_)));
        acts
    }

    fn type_letters(&mut self, s: &str) -> Vec<Action> {
        let mut all = Vec::new();
        for c in s.chars() {
            all.extend(self.tap(&c.to_string()));
        }
        all
    }
}

fn commits(acts: &[Action]) -> Vec<String> {
    acts.iter()
        .filter_map(|a| match a {
            Action::Commit(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

const TEXT: u32 = 1;

#[test]
fn pinyin_space_takes_the_first_candidate() {
    let mut t = T::new("space");
    t.start(TEXT, 0);
    let acts = t.type_letters("nihao");
    assert_eq!(acts.last(), Some(&Action::Composing("ni hao".into())));
    let acts = t.tap("空格");
    assert_eq!(commits(&acts), vec!["你好"]);
    // Predictions are not available in this tiny dictionary; the bar goes idle with its tools.
}

#[test]
fn delete_right_after_space_brings_the_letters_back() {
    let mut t = T::new("undo");
    t.start(TEXT, 0);
    t.type_letters("nihao");
    t.tap("空格");
    let acts = t.tap("删除");
    assert_eq!(acts, vec![Action::QueryTextBefore { id: 1, n: 2 }]);
    let f = t.kb.answer(1, Some("你好"), false);
    assert_eq!(f.actions[0], Action::DeleteBefore(2));
    assert_eq!(f.actions[1], Action::Composing("ni hao".into()));
    // If the text before the cursor is something else, it is an ordinary delete.
    t.tap("空格");
    t.tap("删除");
    let f = t.kb.answer(1, Some("xx"), false);
    assert!(f.actions.contains(&Action::Backspace));
}

#[test]
fn enter_types_the_letters_and_candidates_can_be_picked() {
    let mut t = T::new("enter");
    t.start(TEXT, 0);
    t.type_letters("zhongguo");
    assert_eq!(commits(&t.tap("换行")), vec!["zhongguo"]);
    t.type_letters("wo");
    let f = t.kb.bar(0, 0);
    assert_eq!(commits(&f.actions), vec!["我"]);
}

#[test]
fn double_space_types_a_full_stop() {
    let mut t = T::new("double");
    t.start(TEXT, 0);
    assert_eq!(commits(&t.tap("空格")), vec![" "]);
    let acts = t.tap("空格");
    assert_eq!(acts, vec![Action::QueryTextBefore { id: 2, n: 2 }]);
    let f = t.kb.answer(2, Some("好 "), false);
    assert_eq!(f.actions[0], Action::DeleteBefore(1));
    assert_eq!(commits(&f.actions), vec!["。"]);
}

#[test]
fn password_fields_type_plain_letters_and_have_no_globe_effect() {
    let mut t = T::new("password");
    // TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD
    t.start(TEXT | 0x80, 0);
    let acts = t.type_letters("ab");
    assert_eq!(commits(&acts), vec!["a", "b"]);
}

#[test]
fn long_press_types_the_digit_and_delete_repeats() {
    let mut t = T::new("long");
    t.start(TEXT, 0);
    let (x, y) = t.centre("q");
    let f = t.kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, 5000);
    assert_eq!(f.wake_at, 5000 + 380);
    // The row of variants opens; the digit is chosen and typed on release.
    let f = t.kb.tick(5380);
    assert!(commits(&f.actions).is_empty());
    let f = t.kb.touch_event(TOUCH_UP, 0, x, y, x, y, 5400);
    assert_eq!(commits(&f.actions), vec!["1"]);

    let (x, y) = t.centre("删除");
    let f = t.kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, 6000);
    assert!(f.actions.contains(&Action::Backspace));
    assert_eq!(f.wake_at, 6380);
    let f = t.kb.tick(6400);
    assert!(f.actions.contains(&Action::Backspace));
    assert_eq!(f.wake_at, 6470);
    let f = t.kb.touch_event(TOUCH_UP, 0, x, y, x, y, 6450);
    assert_eq!(f.wake_at, -1);
}

#[test]
fn the_enter_key_performs_the_editor_action() {
    let mut t = T::new("action");
    // IME_ACTION_SEND
    t.start(TEXT, 4);
    let acts = t.tap("发送");
    assert_eq!(acts, vec![Action::EditorAction(4)]);
}

#[test]
fn the_menu_switches_to_floating_and_remembers_it() {
    let mut t = T::new("float");
    let f = t.start(TEXT, 0);
    // The idle bar: the clipboard and "⋯".
    assert_eq!(
        f.bar.unwrap().tools,
        vec![frame::TOOL_CLIPBOARD, frame::TOOL_MORE]
    );
    let f = t.kb.bar(2, frame::TOOL_MORE as i32);
    assert!(f.bar.unwrap().menu);
    // A phone has no room to split: one piece, floating, one-handed, settings.
    let labels: Vec<String> =
        t.kb.nodes()
            .iter()
            .take(5)
            .map(|n| n.label.clone())
            .collect();
    assert_eq!(
        labels,
        [
            "一体键盘",
            "悬浮键盘",
            "单手键盘（左）",
            "单手键盘（右）",
            "设置"
        ]
    );
    let (x, y) = t.centre("悬浮键盘");
    t.kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, 5000);
    let f = t.kb.touch_event(TOUCH_UP, 0, x, y, x, y, 5050);
    let l = f.layout.unwrap();
    assert!(l.full_window);
    assert!(l.width <= 360.0 * 3.0 + 1.0);
    // Saved and back on the next keyboard.
    t.kb.save().unwrap();
    let mut again = Keyboard::new(&t.dir, &t.dir, "zh");
    let f = again.window(phone());
    assert!(f.layout.unwrap().full_window);
}

#[test]
fn the_emoji_key_opens_the_panel_and_types() {
    let mut t = T::new("emoji");
    t.start(TEXT, 0);
    t.tap("表情");
    let f = t.kb.bar(0, 0);
    assert_eq!(commits(&f.actions), vec!["😀"]);
    let f = t.kb.bar(0, 5);
    let fifth = commits(&f.actions)[0].clone();
    let b = f.bar.unwrap();
    assert_eq!(b.mode, frame::BAR_EMOJI);
    assert!(b.expanded);
    assert_eq!(b.tools, vec![frame::TOOL_KEYBOARD, frame::TOOL_DELETE]);
    assert_eq!(
        t.kb.bar(2, frame::TOOL_DELETE as i32).actions,
        vec![Action::Backspace, Action::Haptic(0)]
    );
    // The strip stays usable under the panel; the keys do not.
    assert!(t.kb.nodes().iter().all(|n| n.label != "q"));
    assert!(t.kb.nodes().iter().any(|n| n.label == "语音输入"));
    let f = t.kb.bar(2, frame::TOOL_KEYBOARD as i32);
    assert_eq!(f.bar.unwrap().mode, frame::BAR_IDLE);
    // Recent ones come first next time.
    t.tap("表情");
    let f = t.kb.bar(0, 0);
    assert_eq!(commits(&f.actions), vec![fifth]);
}

#[test]
fn the_strip_switches_language_picker_and_voice() {
    let mut t = T::new("strip");
    t.start(TEXT, 0);
    assert_eq!(t.tap("切换输入法"), vec![Action::ImePicker]);
    t.tap("切换到英文");
    assert!(t.kb.nodes().iter().any(|n| n.label == "切换到中文"));
    let acts = t.tap("语音输入");
    assert!(acts.contains(&Action::VoiceStart));
    let f = t.kb.voice(0, None);
    assert!(f.actions.is_empty());
    assert!(t.kb.nodes().iter().any(|n| n.label == "停止语音输入"));
    let f = t.kb.voice(1, Some("今天"));
    assert_eq!(f.actions, vec![Action::Composing("今天".into())]);
    let f = t.kb.voice(2, Some("今天下午"));
    assert_eq!(commits(&f.actions), vec!["今天下午"]);
    t.kb.voice(3, None);
    assert!(t.kb.nodes().iter().any(|n| n.label == "语音输入"));
}

#[test]
fn frames_encode_and_parse() {
    let mut t = T::new("encode");
    let f = t.start(TEXT, 0);
    let back = Frame::parse(&f.encode()).unwrap();
    assert_eq!(back.actions, f.actions);
    assert!(!back.ops.is_empty());
    assert_eq!(back.palette.len(), 10);
}

#[test]
fn degraded_keyboard_still_types() {
    let d = dir("degraded");
    let mut kb = Keyboard::degraded(&d, &d, "en", Some(phone()));
    let f = kb.start_input(TEXT, 0, false);
    assert!(f.flags & frame::F_DEGRADED != 0);
    let n = kb.nodes();
    let k = n.iter().find(|n| n.label == "k" || n.label == "K").unwrap();
    let f = kb.node_click(k.id as i32);
    assert_eq!(commits(&f.actions).len(), 1);
}

#[test]
fn a_failed_dictionary_is_not_asked_for_again() {
    let d = dir("failed");
    let mut kb = Keyboard::new(&d, &d, "zh");
    assert!(kb.window(phone()).actions.contains(&Action::LoadDictionary));
    kb.dictionary_failed();
    assert!(!kb.refresh().actions.contains(&Action::LoadDictionary));
    // Still types (letters while there is no dictionary).
    let f = kb.start_input(TEXT, 0, false);
    assert!(!f.ops.is_empty());
}

fn clip_open(t: &mut T) -> Frame {
    let f = t.kb.bar(2, frame::TOOL_CLIPBOARD as i32);
    assert_eq!(
        f.actions.last(),
        Some(&Action::QueryClipboard { id: 4 }),
        "the clipboard is read when the panel opens"
    );
    f
}

#[test]
fn clipboard_panel_lists_and_types() {
    let mut t = T::new("clip");
    t.start(TEXT, 0);
    t.kb.clip_synced("来自电脑的文字", 2000);
    clip_open(&mut t);
    let f = t.kb.answer(4, Some("copied here"), false);
    assert!(f.bar.unwrap().clipboard);
    let nodes = t.kb.nodes();
    let local = nodes
        .iter()
        .find(|n| n.label.starts_with("copied here"))
        .unwrap();
    assert!(
        nodes
            .iter()
            .any(|n| n.label.contains("来自电脑的文字") && n.label.contains("来自其他设备"))
    );
    let f = t.kb.node_click(local.id as i32);
    assert_eq!(commits(&f.actions), vec!["copied here"]);
    assert!(!f.bar.unwrap().clipboard, "picking closes the panel");
}

#[test]
fn sensitive_clips_are_masked_and_password_fields_have_no_panel() {
    let mut t = T::new("clipsecret");
    t.start(TEXT, 0);
    clip_open(&mut t);
    t.kb.answer(4, Some("hunter2"), true);
    let nodes = t.kb.nodes();
    assert!(nodes.iter().all(|n| !n.label.contains("hunter2")));
    assert!(nodes.iter().any(|n| n.label.contains("敏感")));
    // A password field closes it and offers no tool.
    let f = t.start(TEXT | 0x80, 0);
    let bar = f.bar.unwrap();
    assert!(!bar.clipboard && !bar.tools.contains(&frame::TOOL_CLIPBOARD));
    let f = t.kb.bar(2, frame::TOOL_CLIPBOARD as i32);
    assert!(
        !f.actions
            .iter()
            .any(|a| matches!(a, Action::QueryClipboard { .. }))
    );
}

#[test]
fn touches_in_the_edge_margin_reach_the_edge_key() {
    let mut t = T::new("margin");
    t.start(TEXT, 0);
    let (_, y) = t.centre("q");
    t.kb.touch_event(TOUCH_DOWN, 0, 1.0, y, 1.0, y, 9000);
    let f = t.kb.touch_event(TOUCH_UP, 0, 1.0, y, 1.0, y, 9060);
    assert!(
        f.actions
            .iter()
            .any(|a| matches!(a, Action::Composing(s) if s == "q"))
    );
}

impl T {
    fn down(&mut self, id: i32, (x, y): (f32, f32)) -> Vec<Action> {
        self.time += 60;
        self.kb
            .touch_event(TOUCH_DOWN, id, x, y, x, y, self.time)
            .actions
    }
    fn move_to(&mut self, id: i32, (x, y): (f32, f32)) -> Vec<Action> {
        self.time += 30;
        self.kb
            .touch_event(TOUCH_MOVE, id, x, y, x, y, self.time)
            .actions
    }
    fn up(&mut self, id: i32, (x, y): (f32, f32)) -> Vec<Action> {
        self.time += 60;
        self.kb
            .touch_event(TOUCH_UP, id, x, y, x, y, self.time)
            .actions
    }
    fn english(&mut self) {
        self.start(TEXT, 0);
        self.tap("切换到英文");
    }
}

#[test]
fn sliding_to_the_next_key_types_that_key() {
    let mut t = T::new("slide");
    t.english();
    let (q, w) = (t.centre("q"), t.centre("w"));
    t.down(0, q);
    t.move_to(0, ((q.0 + w.0) / 2.0, q.1));
    t.move_to(0, w);
    let acts = t.up(0, w);
    assert_eq!(commits(&acts), vec!["w"]);
}

#[test]
fn a_long_press_row_follows_the_finger() {
    let mut t = T::new("variants");
    t.english();
    let e = t.centre("e");
    t.down(0, e);
    t.time += 400;
    t.kb.tick(t.time);
    // Variants of e: 3, è, é, ...; one key width to the right is è, two is é.
    let w = t.centre("r").0 - e.0;
    t.move_to(0, (e.0 + 2.0 * w, e.1 - 100.0));
    let acts = t.up(0, (e.0 + 2.0 * w, e.1 - 100.0));
    assert_eq!(commits(&acts), vec!["é"]);
    // In Chinese the comma key's row starts with its full stop.
    t.tap("切换到中文");
    let c = t.centre("，");
    t.down(0, c);
    t.time += 400;
    t.kb.tick(t.time);
    assert_eq!(commits(&t.up(0, c)), vec!["。"]);
}

#[test]
fn held_shift_capitalises_until_released() {
    let mut t = T::new("shift");
    t.english();
    let (sh, a, b, c) = (
        t.centre("大写"),
        t.centre("a"),
        t.centre("b"),
        t.centre("c"),
    );
    t.down(1, sh);
    let mut acts = t.down(0, a);
    acts.extend(t.up(0, a));
    acts.extend(t.down(0, b));
    acts.extend(t.up(0, b));
    t.up(1, sh);
    assert_eq!(commits(&acts), vec!["A", "B"]);
    let acts = t.tap("c");
    assert_eq!(commits(&acts), vec!["c"]);
    let _ = c;
    // A plain tap still capitalises one letter.
    t.tap("大写");
    assert_eq!(commits(&t.tap("A")), vec!["A"]);
    assert_eq!(commits(&t.tap("b")), vec!["b"]);
}

#[test]
fn hold_123_slide_to_a_symbol_and_come_back() {
    let mut t = T::new("slide123");
    t.english();
    let page = t.centre("数字和符号");
    t.down(0, page);
    // The symbol page is up while the finger is still down.
    let one = t.centre("1");
    t.move_to(0, one);
    let acts = t.up(0, one);
    assert_eq!(commits(&acts), vec!["1"]);
    assert!(t.kb.nodes().iter().any(|n| n.label == "q"));
    // A tap opens the page and it stays; a space after a symbol goes back.
    t.tap("数字和符号");
    assert_eq!(commits(&t.tap("-")), vec!["-"]);
    assert!(t.kb.nodes().iter().any(|n| n.label == "1"));
    t.tap("空格");
    assert!(t.kb.nodes().iter().any(|n| n.label == "q"));
    // An apostrophe goes back at once.
    t.tap("数字和符号");
    t.tap("'");
    assert!(t.kb.nodes().iter().any(|n| n.label == "q"));
}

#[test]
fn trackpad_selects_with_a_second_finger_or_by_holding_still() {
    let mut t = T::new("trackpad");
    t.start(TEXT, 0);
    let sp = t.centre("空格");
    t.down(0, sp);
    t.time += 400;
    t.kb.tick(t.time);
    // 40 dp right: the cursor moves (10 dp a step).
    let acts = t.move_to(0, (sp.0 + 120.0, sp.1));
    assert!(acts.contains(&Action::Key(22)));
    assert!(!acts.iter().any(|a| matches!(a, Action::KeyShift(_))));
    // A second finger: moves now select.
    let q = t.centre("q");
    t.down(1, q);
    let acts = t.move_to(0, (sp.0 + 60.0, sp.1));
    assert!(acts.contains(&Action::KeyShift(21)));
    t.up(1, q);
    t.up(0, (sp.0 + 60.0, sp.1));
    // Nothing was typed by either finger.
    assert!(t.kb.nodes().iter().any(|n| n.label == "q"));

    // Holding still after the trackpad starts also selects.
    t.down(0, sp);
    t.time += 400;
    t.kb.tick(t.time);
    t.time += 400;
    t.kb.tick(t.time);
    let acts = t.move_to(0, (sp.0 - 60.0, sp.1));
    assert!(acts.contains(&Action::KeyShift(21)));
    let acts = t.up(0, (sp.0 - 60.0, sp.1));
    assert!(commits(&acts).is_empty());
}

#[test]
fn held_delete_goes_word_by_word() {
    let mut t = T::new("delword");
    t.start(TEXT, 0);
    let del = t.centre("删除");
    let f =
        t.kb.touch_event(TOUCH_DOWN, 0, del.0, del.1, del.0, del.1, 10_000);
    let mut wake = f.wake_at;
    let (mut chars, mut word_at) = (0, None);
    for _ in 0..60 {
        let f = t.kb.tick(wake);
        if f.actions
            .contains(&Action::QueryTextBefore { id: 5, n: 64 })
        {
            word_at = Some(wake);
            break;
        }
        chars += f
            .actions
            .iter()
            .filter(|a| **a == Action::Backspace)
            .count();
        wake = f.wake_at;
    }
    // About 1.8 s of single characters first.
    let at = word_at.expect("no word-wise delete");
    assert!(
        chars >= 20 && (1700..2000).contains(&(at - 10_000)),
        "{chars} {at}"
    );
    let f = t.kb.answer(5, Some("see you tomorrow"), false);
    assert_eq!(f.actions, vec![Action::DeleteBefore(8)]);
}

impl T {
    fn config(&mut self, json: &str) {
        std::fs::write(self.dir.join("config.json"), json).unwrap();
        self.kb.refresh();
    }
}

fn bar_items(f: &Frame) -> Vec<String> {
    f.bar.as_ref().map(|b| b.items.clone()).unwrap_or_default()
}

#[test]
fn text_replacement_in_chinese_comes_first() {
    let mut t = T::new("shortcut-zh");
    t.config(r#"{"shortcuts":[{"code":"wdyx","phrase":"me@example.com"}]}"#);
    t.start(TEXT, 0);
    t.type_letters("wdy");
    let (x, y) = t.centre("x");
    t.time += 100;
    t.kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, t.time);
    let f = t.kb.touch_event(TOUCH_UP, 0, x, y, x, y, t.time + 50);
    assert_eq!(bar_items(&f)[0], "me@example.com");
    assert_eq!(commits(&t.tap("空格")), vec!["me@example.com"]);
}

#[test]
fn text_replacement_in_english_on_space_and_delete_reverts() {
    let mut t = T::new("shortcut-en");
    t.config(r#"{"shortcuts":[{"code":"omw","phrase":"On my way!"}]}"#);
    t.english();
    t.type_letters("om");
    let (x, y) = t.centre("w");
    t.time += 100;
    t.kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, t.time);
    let f = t.kb.touch_event(TOUCH_UP, 0, x, y, x, y, t.time + 50);
    assert_eq!(bar_items(&f), vec!["On my way!"]);
    let acts = t.tap("空格");
    assert_eq!(acts, vec![Action::QueryTextBefore { id: 6, n: 3 }]);
    let f = t.kb.answer(6, Some("omw"), false);
    assert_eq!(f.actions[0], Action::DeleteBefore(3));
    assert_eq!(commits(&f.actions), vec!["On my way! "]);
    // Delete right after takes it back.
    let acts = t.tap("删除");
    assert_eq!(acts, vec![Action::QueryTextBefore { id: 7, n: 11 }]);
    let f = t.kb.answer(7, Some("On my way! "), false);
    assert_eq!(f.actions[0], Action::DeleteBefore(11));
    assert_eq!(commits(&f.actions), vec!["omw "]);
    // A word that is not a code is left alone.
    t.type_letters("om");
    assert_eq!(commits(&t.tap("空格")), vec![" "]);
}

#[test]
fn fuzzy_pinyin_reads_z_as_zh() {
    let mut t = T::new("fuzzy");
    t.start(TEXT, 0);
    t.type_letters("zongguo");
    let first = |t: &mut T| {
        let f = t.kb.refresh();
        bar_items(&f).first().cloned().unwrap_or_default()
    };
    assert_ne!(first(&mut t), "中国");
    t.config(r#"{"fuzzy":["z-zh"]}"#);
    assert_eq!(first(&mut t), "中国");
}

#[test]
fn sound_and_haptics_follow_the_settings() {
    let mut t = T::new("sound");
    t.start(TEXT, 0);
    let q = t.centre("q");
    let acts = t.down(0, q);
    t.up(0, q);
    assert!(acts.contains(&Action::Haptic(0)));
    assert!(!acts.iter().any(|a| matches!(a, Action::Sound(_))));
    t.config(r#"{"sound":true,"haptics":false}"#);
    let sp = t.centre("空格");
    let acts = t.down(0, sp);
    t.up(0, sp);
    assert!(acts.contains(&Action::Sound(2)));
    assert!(!acts.iter().any(|a| matches!(a, Action::Haptic(_))));
}

#[test]
fn flick_down_types_the_symbol_above_on_large_screens_only() {
    let mut t = T::new("flick");
    t.english();
    // Phone: moving down from e reaches d (sliding to the next key).
    let (e, d) = (t.centre("e"), t.centre("d"));
    t.down(0, e);
    t.move_to(0, d);
    assert_eq!(commits(&t.up(0, d)), vec!["d"]);
    // Unfolded (split): a short flick down on e types 3.
    t.kb.window(Window {
        width: 2190.0,
        height: 2469.0,
        ..phone()
    });
    let e = t.centre("e");
    let h = {
        let n = t.kb.nodes();
        let r = n.iter().find(|n| n.label == "e").unwrap().rect;
        r[3] - r[1]
    };
    t.down(0, e);
    t.move_to(0, (e.0 + 5.0, e.1 + 0.6 * h));
    assert_eq!(commits(&t.up(0, (e.0 + 5.0, e.1 + 0.6 * h))), vec!["3"]);
    // Back up before release: the letter.
    t.down(0, e);
    t.move_to(0, (e.0, e.1 + 0.6 * h));
    t.move_to(0, e);
    assert_eq!(commits(&t.up(0, e)), vec!["e"]);
}

#[test]
fn one_handed_from_the_menu_and_back() {
    let mut t = T::new("onehand");
    t.start(TEXT, 0);
    t.kb.bar(2, frame::TOOL_MORE as i32);
    let (x, y) = t.centre("单手键盘（右）");
    t.kb.touch_event(TOUCH_DOWN, 0, x, y, x, y, 5000);
    t.kb.touch_event(TOUCH_UP, 0, x, y, x, y, 5050);
    let q = t.centre("q");
    let expand = t.centre("恢复全宽键盘");
    assert!(expand.0 < q.0);
    // Typing works as usual.
    assert_eq!(
        t.type_letters("ni").last(),
        Some(&Action::Composing("ni".into()))
    );
    t.tap("空格");
    t.tap("恢复全宽键盘");
    assert!(!t.kb.nodes().iter().any(|n| n.label == "恢复全宽键盘"));
    assert!(t.centre("q").0 < q.0);
}

#[test]
fn large_screens_put_undo_redo_paste_after_the_clipboard() {
    let mut t = T::new("editbar");
    t.kb.window(Window {
        width: 2190.0,
        height: 2469.0,
        ..phone()
    });
    let f = t.start(TEXT, 0);
    assert_eq!(
        f.bar.unwrap().tools,
        vec![
            frame::TOOL_CLIPBOARD,
            frame::TOOL_UNDO,
            frame::TOOL_REDO,
            frame::TOOL_PASTE,
            frame::TOOL_MORE
        ]
    );
    // Pinyin being typed is committed first, then the editor undoes.
    t.type_letters("ni");
    let a = t.kb.bar(2, frame::TOOL_UNDO as i32).actions;
    let undo = a.iter().position(|a| *a == Action::Edit(frame::EDIT_UNDO));
    let commit = a
        .iter()
        .position(|a| matches!(a, Action::Commit(_) | Action::FinishComposing));
    assert!(undo.is_some() && commit.is_some() && commit < undo, "{a:?}");
    assert!(
        t.kb.bar(2, frame::TOOL_REDO as i32)
            .actions
            .contains(&Action::Edit(frame::EDIT_REDO))
    );
    assert!(
        t.kb.bar(2, frame::TOOL_PASTE as i32)
            .actions
            .contains(&Action::Edit(frame::EDIT_PASTE))
    );
    // Password fields keep undo, redo and paste but not the clipboard history.
    let f = t.start(0x81, 0);
    assert_eq!(
        f.bar.unwrap().tools,
        vec![
            frame::TOOL_UNDO,
            frame::TOOL_REDO,
            frame::TOOL_PASTE,
            frame::TOOL_MORE
        ]
    );
}

#[test]
fn the_strip_hides_the_keyboard_from_its_left_end() {
    let mut t = T::new("hide");
    t.start(TEXT, 0);
    // Left of 中/英, at the strip's left end.
    let (hide, globe) = (t.centre("收起键盘"), t.centre("切换到英文"));
    assert!(hide.0 < globe.0 && (hide.1 - globe.1).abs() < 1.0);
    assert!(t.tap("收起键盘").contains(&Action::Hide));
    // Pinyin being typed goes in first.
    t.type_letters("ni");
    let a = t.tap("收起键盘");
    let commit = a.iter().position(|a| matches!(a, Action::Commit(_)));
    let hidden = a.iter().position(|a| *a == Action::Hide);
    assert!(
        commit.is_some() && hidden.is_some() && commit < hidden,
        "{a:?}"
    );
    // Still there over the emoji panel.
    t.tap("表情");
    assert!(t.tap("收起键盘").contains(&Action::Hide));
}
