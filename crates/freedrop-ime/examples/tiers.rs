//! Compares dictionary tiers on a fixed set of inputs: how often the expected word is the first
//! candidate, or among the first five, plus decode time and (on Linux) resident memory.
//!
//! Usage: cargo run --release --example tiers -- [--sample FROM.lex] LAYER.lex [LAYER.lex...]
//! The layers are opened together, as the keyboard does for a tier. With `--sample`, the cases
//! are instead 200 words spread evenly over FROM.lex (typed in full pinyin): the long tail that
//! only some tiers have.
use std::time::Instant;

/// (letters, expected text). Everyday phrases, abbreviations, idioms, names, newer and technical
/// words: the kinds of input where the tiers differ.
const CASES: &[(&str, &str)] = &[
    // everyday
    ("nihao", "你好"),
    ("xiexie", "谢谢"),
    ("women", "我们"),
    ("jintian", "今天"),
    ("mingtianjian", "明天见"),
    ("chifanlema", "吃饭了吗"),
    ("zaijia", "在家"),
    ("dianhua", "电话"),
    ("kuaidi", "快递"),
    ("shoujihaoma", "手机号码"),
    ("wobuzhidaozenmeban", "我不知道怎么办"),
    ("jintiantianqibucuo", "今天天气不错"),
    ("xiabanlema", "下班了吗"),
    ("haojiubujian", "好久不见"),
    ("meiwenti", "没问题"),
    // abbreviations
    ("bjdx", "北京大学"),
    ("wsm", "为什么"),
    ("zgr", "中国人"),
    ("xxs", "小学生"),
    ("dsj", "大数据"),
    // idioms and set phrases
    ("yishierniao", "一石二鸟"),
    ("huashetianzu", "画蛇添足"),
    ("zixiangmaodun", "自相矛盾"),
    ("yimuliaoran", "一目了然"),
    ("bujiansanbusan", "不见不散"),
    ("qianlizhixingshiyuzuxia", "千里之行始于足下"),
    // places and names
    ("shanghai", "上海"),
    ("haerbin", "哈尔滨"),
    ("wulumuqi", "乌鲁木齐"),
    ("zhugeliang", "诸葛亮"),
    ("luxun", "鲁迅"),
    ("zhoujielun", "周杰伦"),
    ("masike", "马斯克"),
    ("shenzhenwan", "深圳湾"),
    ("xihu", "西湖"),
    // newer words
    ("neijuan", "内卷"),
    ("tangping", "躺平"),
    ("dagongren", "打工人"),
    ("tanzhonghe", "碳中和"),
    ("yuanyuzhou", "元宇宙"),
    ("jiankangma", "健康码"),
    ("hesuanjiance", "核酸检测"),
    ("zhibodaihuo", "直播带货"),
    ("waimaixiaoge", "外卖小哥"),
    ("duanshipin", "短视频"),
    // technical
    ("rengongzhineng", "人工智能"),
    ("jiqixuexi", "机器学习"),
    ("shenjingwangluo", "神经网络"),
    ("juanjishenjingwangluo", "卷积神经网络"),
    ("caozuoxitong", "操作系统"),
    ("shujuku", "数据库"),
    ("qukuailian", "区块链"),
    ("yunjisuan", "云计算"),
    ("bianyiqi", "编译器"),
    ("liangzijisuanji", "量子计算机"),
    ("dayuyanmoxing", "大语言模型"),
    ("kaiyuanxiangmu", "开源项目"),
    ("zidonghuaceshi", "自动化测试"),
    ("ruanjiangongchengshi", "软件工程师"),
    ("shoujikehuduan", "手机客户端"),
];

fn rss_kib() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut sampled: Vec<(String, String)> = Vec::new();
    if args.first().map(String::as_str) == Some("--sample") {
        let from =
            freedrop_ime::Lexicon::open(std::path::Path::new(&args[1])).expect("sample dictionary");
        args.drain(..2);
        let n = from.n_readings();
        let mut buf = Vec::new();
        for k in 0..200 {
            let r = from.reading(k * n / 200, &mut buf);
            let letters = from.syllables().format_reading(&buf).replace(' ', "");
            if let Some((text, _)) = from.entries(r, 1).into_iter().next() {
                sampled.push((letters, text));
            }
        }
    }
    let cases: Vec<(&str, &str)> = if sampled.is_empty() {
        CASES.to_vec()
    } else {
        sampled
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect()
    };
    let paths: Vec<std::path::PathBuf> = args.into_iter().map(Into::into).collect();
    let before = rss_kib();
    let t = Instant::now();
    let refs: Vec<&std::path::Path> = paths.iter().map(|p| p.as_path()).collect();
    let engine = freedrop_ime::Engine::open_layers(&refs, None).expect("dictionary opens");
    let open = t.elapsed();
    let mut top1 = 0;
    let mut top5 = 0;
    let mut slowest = std::time::Duration::ZERO;
    let mut total = std::time::Duration::ZERO;
    let mut misses = Vec::new();
    for &(input, want) in &cases {
        let t = Instant::now();
        let d = engine.decode(&freedrop_ime::decoder::keys(input));
        let e = t.elapsed();
        total += e;
        slowest = slowest.max(e);
        let texts: Vec<&str> = d.candidates.iter().map(|c| c.text.as_str()).collect();
        if texts.first() == Some(&want) {
            top1 += 1;
        }
        if texts.iter().take(5).any(|t| *t == want) {
            top5 += 1;
        } else {
            misses.push(format!(
                "{input}->{}",
                texts.first().copied().unwrap_or("-")
            ));
        }
    }
    let n = cases.len();
    println!(
        "{} layer(s): open {:.1?}, top-1 {}/{} ({:.0} %), top-5 {}/{} ({:.0} %), decode avg {:.1?} max {:.1?}",
        paths.len(),
        open,
        top1,
        n,
        100.0 * top1 as f64 / n as f64,
        top5,
        n,
        100.0 * top5 as f64 / n as f64,
        total / n as u32,
        slowest
    );
    if let (Some(a), Some(b)) = (before, rss_kib()) {
        println!(
            "resident memory: {} KiB before, {} KiB after ({} KiB more)",
            a,
            b,
            b.saturating_sub(a)
        );
    }
    if sampled.is_empty() {
        println!("not in top 5: {}", misses.join(", "));
    }
}
