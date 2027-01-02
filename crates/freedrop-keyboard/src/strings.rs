//! The few words the keyboard shows or speaks, in Chinese and English.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub fn from_tag(tag: &str) -> Lang {
        if tag.starts_with("zh") {
            Lang::Zh
        } else {
            Lang::En
        }
    }

    fn pick(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Lang::Zh => zh,
            Lang::En => en,
        }
    }

    /// Label of the enter key for an editor action (`EditorInfo.IME_ACTION_*`), if it has one.
    pub fn enter_label(self, action: u16) -> Option<&'static str> {
        Some(match action {
            2 => self.pick("前往", "Go"),
            3 => self.pick("搜索", "Search"),
            4 => self.pick("发送", "Send"),
            5 => self.pick("下一项", "Next"),
            6 => self.pick("完成", "Done"),
            _ => return None,
        })
    }

    pub fn space(self, chinese: bool) -> &'static str {
        if chinese { "空格" } else { "space" }
    }

    // Spoken names (accessibility).
    pub fn shift(self) -> &'static str {
        self.pick("大写", "Shift")
    }
    pub fn delete(self) -> &'static str {
        self.pick("删除", "Delete")
    }
    pub fn enter(self) -> &'static str {
        self.pick("换行", "Return")
    }
    pub fn globe(self, chinese: bool) -> &'static str {
        match (self, chinese) {
            (Lang::Zh, true) => "切换到英文",
            (Lang::Zh, false) => "切换到中文",
            (Lang::En, true) => "Switch to English",
            (Lang::En, false) => "Switch to Chinese",
        }
    }
    pub fn space_spoken(self) -> &'static str {
        self.pick("空格", "Space")
    }
    pub fn symbols(self) -> &'static str {
        self.pick("数字和符号", "Numbers and symbols")
    }
    pub fn more_symbols(self) -> &'static str {
        self.pick("更多符号", "More symbols")
    }
    pub fn letters(self) -> &'static str {
        self.pick("字母", "Letters")
    }

    // Clipboard panel.
    pub fn clip_current(self) -> &'static str {
        self.pick("当前剪贴板", "On the clipboard")
    }
    pub fn clip_remote(self) -> &'static str {
        self.pick("来自其他设备", "From another device")
    }
    pub fn clip_sensitive(self) -> &'static str {
        self.pick("•••••• 敏感内容，已隐藏", "•••••• Sensitive, hidden")
    }
    pub fn clip_empty(self) -> &'static str {
        self.pick("剪贴板是空的", "The clipboard is empty")
    }
    pub fn clip_clear(self) -> &'static str {
        self.pick("清空", "Clear")
    }
    pub fn clip_back(self) -> &'static str {
        self.pick("返回键盘", "Back to keyboard")
    }
    pub fn emoji(self) -> &'static str {
        self.pick("表情", "Emoji")
    }
    pub fn hide(self) -> &'static str {
        self.pick("收起键盘", "Hide keyboard")
    }
    pub fn ime_switch(self) -> &'static str {
        self.pick("切换输入法", "Switch keyboard")
    }
    pub fn voice(self, listening: bool) -> &'static str {
        if listening {
            self.pick("停止语音输入", "Stop voice input")
        } else {
            self.pick("语音输入", "Voice input")
        }
    }
    pub fn menu_whole(self) -> &'static str {
        self.pick("一体键盘", "One-piece keyboard")
    }
    pub fn menu_split(self) -> &'static str {
        self.pick("分体键盘", "Split keyboard")
    }
    pub fn menu_floating(self) -> &'static str {
        self.pick("悬浮键盘", "Floating keyboard")
    }
    pub fn menu_left(self) -> &'static str {
        self.pick("单手键盘（左）", "One-handed (left)")
    }
    pub fn menu_right(self) -> &'static str {
        self.pick("单手键盘（右）", "One-handed (right)")
    }
    pub fn one_hand_expand(self) -> &'static str {
        self.pick("恢复全宽键盘", "Full-width keyboard")
    }
    pub fn menu_settings(self) -> &'static str {
        self.pick("设置", "Settings")
    }
    /// "3 分钟前" / "3 min ago", or "刚刚" / "just now".
    pub fn ago(self, ms: i64) -> String {
        let min = ms / 60_000;
        match (self, min) {
            (Lang::Zh, 0) => "刚刚".into(),
            (Lang::En, 0) => "just now".into(),
            (Lang::Zh, m) => format!("{m} 分钟前"),
            (Lang::En, m) => format!("{m} min ago"),
        }
    }
}
