//! Decodes some inputs with a compiled dictionary and prints the top candidates and timings.
//! Usage: cargo run --release --example try -- DICT.lex [letters...]
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let t = Instant::now();
    let mut engine = freedrop_ime::Engine::open(std::path::Path::new(&args[0]), None).unwrap();
    // FUZZY="z-zh,in-ing" turns on fuzzy pinyin pairs.
    if let Ok(f) = std::env::var("FUZZY") {
        let rules: Vec<_> = f
            .split(',')
            .filter_map(freedrop_ime::Rule::from_name)
            .collect();
        engine.set_fuzzy(&rules);
    }
    println!("open {:.1?}", t.elapsed());
    let inputs: Vec<String> = if args.len() > 1 {
        args[1..].to_vec()
    } else {
        [
            "nihao",
            "zhongguo",
            "beijingdaxue",
            "bjdx",
            "jintiantianqibucuo",
            "xian",
            "xi'an",
            "fangan",
            "woxianzaizaigongsi",
            "zhongg",
            "shurufa",
            "wobuzhidaozenmeban",
            "zg",
            "nihai",
            "nihoa",
            "zhpngguo",
            "yixiazi",
            "haode",
            "mingtianjian",
            "wsm",
            "dianhua",
            "shoujihaoma",
            "jisuanji",
            "renmin",
            "zhonghuarenmingongheguo",
            "kuaidi",
            "chifanlema",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    };
    for s in inputs {
        let t = Instant::now();
        let d = engine.decode(&freedrop_ime::decoder::keys(&s));
        let el = t.elapsed();
        let t2 = Instant::now();
        let nl = engine.next_letters(s.as_bytes());
        let el2 = t2.elapsed();
        let mut top: Vec<(usize, f32)> = nl.iter().copied().enumerate().collect();
        top.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top: String = top
            .iter()
            .take(4)
            .map(|(i, p)| format!("{}{:.2} ", (b'a' + *i as u8) as char, p))
            .collect();
        let c: Vec<String> = d
            .candidates
            .iter()
            .take(8)
            .map(|c| format!("{}{}", c.text, if c.corrected { "*" } else { "" }))
            .collect();
        println!(
            "{s:<26} [{}] {:>7.1?} {:>7.1?} | {} | next {top}",
            d.preedit,
            el,
            el2,
            c.join(" ")
        );
    }
    let t = Instant::now();
    for w in ["中国", "今天", "我", "用", "的"] {
        println!("{w} → {:?}", engine.predict_scored(w, 12));
    }
    println!("predict {:.1?}", t.elapsed());
}
