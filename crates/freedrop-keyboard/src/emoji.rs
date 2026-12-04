//! The emoji panel's list: recently typed emoji first, then a fixed selection of common ones,
//! grouped (faces, gestures, hearts and symbols, animals and nature, food, things). The system's
//! emoji font draws them; the list only holds the text.

/// How many recently typed emoji are remembered.
pub const RECENT: usize = 16;

const FACES: &str = "😀 😃 😄 😁 😆 😅 🤣 😂 🙂 🙃 😉 😊 😇 🥰 😍 🤩 😘 😗 😚 😙 😋 😛 😜 🤪 😝 🤑 🤗 🤭 🤫 🤔 🤐 🤨 😐 😑 😶 😏 😒 🙄 😬 😌 😔 😪 🤤 😴 😷 🤒 🤕 🤢 🤮 🥵 🥶 🥴 😵 🤯 🥳 😎 🤓 🧐 😕 😟 🙁 😮 😯 😲 😳 🥺 😦 😧 😨 😰 😥 😢 😭 😱 😖 😣 😞 😓 😩 😫 🥱 😤 😡 😠 🤬 😈 💀 💩 🤡 👻 👽 🤖 😺 😸 😹 😻 😼 😽 🙀 😿 😾";
const GESTURES: &str = "👍 👎 👌 🤌 ✌️ 🤞 🤟 🤘 🤙 👈 👉 👆 👇 ☝️ ✋ 🤚 🖐️ 🖖 👋 👏 🙌 👐 🤲 🤝 🙏 ✍️ 💪 🫶 🙇 🙋 🙆 🙅 🤷 🤦 💁 🧑‍💻 👀 🧠";
const HEARTS: &str = "❤️ 🧡 💛 💚 💙 💜 🖤 🤍 🤎 💔 ❣️ 💕 💞 💓 💗 💖 💘 💝 💯 💢 💥 💫 💦 💨 💬 💭 💤 ✨ ⭐ 🌟 🔥 🎉 🎊 ✅ ❌ ❓ ❗ ⚠️ 🆗 🆒 🆕 🔴 🟢 🔵";
const NATURE: &str = "🐶 🐱 🐭 🐹 🐰 🦊 🐻 🐼 🐨 🐯 🦁 🐮 🐷 🐸 🐵 🙈 🙉 🙊 🐔 🐧 🐦 🐤 🦆 🦉 🐺 🐴 🦄 🐝 🦋 🐌 🐞 🐢 🐍 🐙 🐠 🐬 🐳 🌸 🌹 🌻 🌷 🌱 🌲 🌳 🍀 🍁 🌈 ☀️ 🌙 ⛅ 🌧️ ❄️ ⚡ 🌊";
const FOOD: &str = "🍎 🍊 🍋 🍌 🍉 🍇 🍓 🍒 🍑 🥭 🍍 🥝 🍅 🥑 🌽 🥕 🍞 🧀 🍳 🍔 🍟 🍕 🌭 🍜 🍝 🍣 🍱 🥟 🍚 🍙 🍦 🍰 🎂 🍫 🍬 🍭 🍩 🍪 ☕ 🍵 🧋 🍺 🍻 🥂 🍷";
const THINGS: &str = "⚽ 🏀 🏸 🏓 🎮 🎲 🎯 🎵 🎶 🎤 🎧 🎁 🎈 📱 💻 ⌨️ 📷 📺 🔋 💡 📚 📝 📌 📎 ✂️ 🔒 🔑 💰 💳 🏠 🏢 🚗 🚕 🚌 🚄 ✈️ 🚀 ⏰ 📅 🧧 🏮 🎆";

/// The panel's items: `recent` (most recent first), then the fixed list without repeats.
pub fn items(recent: &[String]) -> Vec<String> {
    let mut out: Vec<String> = recent.to_vec();
    for group in [FACES, GESTURES, HEARTS, NATURE, FOOD, THINGS] {
        for e in group.split(' ') {
            if !out.iter().any(|o| o == e) {
                out.push(e.to_string());
            }
        }
    }
    out
}

/// Puts `e` first in `recent`, keeping at most [`RECENT`].
pub fn used(recent: &mut Vec<String>, e: &str) {
    recent.retain(|r| r != e);
    recent.insert(0, e.to_string());
    recent.truncate(RECENT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_first_without_repeats() {
        let mut recent = Vec::new();
        used(&mut recent, "🔥");
        used(&mut recent, "😂");
        used(&mut recent, "🔥");
        assert_eq!(recent, ["🔥", "😂"]);
        let all = items(&recent);
        assert_eq!(&all[..3], ["🔥", "😂", "😀"]);
        assert_eq!(all.iter().filter(|e| *e == "🔥").count(), 1);
        assert!(all.len() > 250);
        assert!(all.iter().all(|e| !e.is_empty() && !e.contains(' ')));
    }
}
