
use std::{collections::HashSet, env, thread, time::Duration};



use anyhow::Result;

use regex::{Regex, RegexBuilder};

use reqwest::{

    blocking::Client,

    header::{HeaderMap, HeaderValue, ACCEPT_LANGUAGE, USER_AGENT},

    Url,

};



const MARKET_PAGE: &str = "https://www.fishao.net/wiki/market";



fn window(text: &str, at: usize, before: usize, after: usize) -> String {

    let mut s = at.saturating_sub(before);

    while !text.is_char_boundary(s) {

        s -= 1;

    }

    let mut e = (at + after).min(text.len());

    while !text.is_char_boundary(e) {

        e += 1;

    }

    text[s..e].replace('\n', " ")

}



fn main() -> Result<()> {

    let needle = env::args().nth(1).unwrap_or_else(|| "Goldcarp".to_string());



    let mut h = HeaderMap::new();

    h.insert(

        USER_AGENT,

        HeaderValue::from_static(

            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \

             (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",

        ),

    );

    h.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));

    let client = Client::builder()

        .default_headers(h)

        .cookie_store(true)

        .timeout(Duration::from_secs(30))

        .build()?;

    let _ = client.get("https://www.fishao.net/").send();



    let needle_re = RegexBuilder::new(&regex::escape(&needle))

        .case_insensitive(true)

        .build()?;

    let abs_re = Regex::new(r#"/_app/[A-Za-z0-9_./~-]+\.js"#)?;

    let rel_re = Regex::new(r#"["'](\.{1,2}/[A-Za-z0-9_./~-]+\.js)["']"#)?;

    let base = Url::parse(MARKET_PAGE)?;



    let html = client.get(MARKET_PAGE).send()?.error_for_status()?.text()?;

    println!("market page: {} bytes", html.len());

    if let Some(m) = needle_re.find(&html) {

        println!("FOUND '{}' in the market page HTML:", needle);

        println!("  ...{}...", window(&html, m.start(), 200, 200));

    }



    let mut queue: Vec<Url> = abs_re

        .find_iter(&html)

        .filter_map(|m| base.join(m.as_str()).ok())

        .collect();

    let mut seen: HashSet<String> = HashSet::new();

    let mut hits = 0;



    while let Some(url) = queue.pop() {

        if seen.len() >= 250 {

            break;

        }

        if !seen.insert(url.to_string()) {

            continue;

        }

        let text = match client.get(url.clone()).send().and_then(|r| r.text()) {

            Ok(t) => t,

            Err(e) => {

                eprintln!("skip {url}: {e}");

                continue;

            }

        };

        let count = needle_re.find_iter(&text).count();

        if count > 0 {

            hits += 1;

            println!("\nFOUND {count}x in {url} ({} bytes)", text.len());

            if let Some(m) = needle_re.find(&text) {

                println!("  ...{}...", window(&text, m.start(), 150, 150));

            }

        }

        for c in rel_re.captures_iter(&text) {

            if let Ok(u) = url.join(&c[1]) {

                queue.push(u);

            }

        }

        for m in abs_re.find_iter(&text) {

            if let Ok(u) = base.join(m.as_str()) {

                queue.push(u);

            }

        }

        thread::sleep(Duration::from_millis(150));

    }



    println!("\nchecked {} files, {} contained '{}'", seen.len(), hits, needle);

    Ok(())

}

