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
}
