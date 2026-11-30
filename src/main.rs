
use std::{

    collections::{BTreeMap, HashSet},

    fs, thread,

    time::Duration,

};



use anyhow::{anyhow, bail, Context, Result};

use chrono::Local;

use regex::Regex;

use reqwest::blocking::Client;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, REFERER, USER_AGENT};

use reqwest::Url;

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use serde_json::Value;



const MARKET_PAGE: &str = "https://www.fishao.net/wiki/market";

const MARKET_URL: &str = "https://www.fishao.net/wiki/market/__data.json";

const DATA_FILE: &str = "fish_data.json";

const INFO_FILE: &str = "fish_info.json";

const TEXT_FILE: &str = "fish_prices.txt";

const HTML_FILE: &str = "docs/index.html";

const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);



const JSON_ACCEPT: &str = "application/json,text/plain,*/*";

const HTML_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";



const PAGE: &str = include_str!("page.html");



// ---------- data types ----------



#[derive(Serialize, Deserialize, Default)]

struct Store {

    last_fetch: String,

    fish: BTreeMap<u32, FishPrice>,

}



#[derive(Serialize, Deserialize, Clone)]

struct FishPrice {

    min: f64,

    max: f64,

    last_price: f64,

    last_shiny: f64,

    last_seen: String,

}



#[derive(Serialize, Deserialize, Clone, Default)]

struct FishInfo {

    name: String,

    min: Option<f64>,

    avg: Option<f64>,

    max: Option<f64>,

}



#[derive(Serialize, Deserialize, Default)]

struct InfoStore {

    updated: String,

    fish: BTreeMap<u32, FishInfo>,

}



struct Row {

    id: u32,

    name: String,

    min: f64,

    avg: Option<f64>,

    max: f64,

    latest: f64,

    shiny: f64,

}



// ---------- small helpers ----------



fn load_json<T: DeserializeOwned + Default>(path: &str) -> T {

    fs::read_to_string(path)

        .ok()

        .and_then(|s| serde_json::from_str(&s).ok())

        .unwrap_or_default()

}



fn save_json<T: Serialize>(path: &str, v: &T) -> Result<()> {

    fs::write(path, serde_json::to_string_pretty(v)?)?;

    Ok(())

}



fn load_store() -> Store {

    load_json(DATA_FILE)

}



fn make_client() -> Result<Client> {

    let mut h = HeaderMap::new();

    h.insert(

        USER_AGENT,

        HeaderValue::from_static(

            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",

        ),

    );

    h.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));



    let client = Client::builder()

        .default_headers(h)

        .cookie_store(true)

        .timeout(Duration::from_secs(30))

        .build()?;



    // Pick up any session cookies first, like a real visit would.

    let _ = client.get("https://www.fishao.net/").send();

    Ok(client)

}



fn fetch_text(client: &Client, url: &str, accept: &str) -> Result<String> {

    let resp = client

        .get(url)

        .header(ACCEPT, accept)

        .header(REFERER, MARKET_PAGE)

        .send()

        .context("request failed")?;

    let status = resp.status();

    let body = resp.text()?;

    if !status.is_success() {

        let snippet: String = body.chars().take(300).collect();

        bail!("HTTP {status}. Response starts with: {snippet}");

    }

    Ok(body)

}



fn tail_of(text: &str, start: usize, len: usize) -> &str {

    let mut e = (start + len).min(text.len());

    while !text.is_char_boundary(e) {

        e -= 1;

    }

    &text[start..e]

}



// ---------- SvelteKit "devalue" decoding ----------

// __data.json stores values in a flat array; objects/arrays hold INDEXES into it.



fn resolve(data: &[Value], idx: i64, depth: u32) -> Value {

    if idx < 0 {

        return if idx == -6 { Value::from(0) } else { Value::Null };

    }

    if depth > 60 {

        return Value::Null;

    }

    let Some(v) = data.get(idx as usize) else {

        return Value::Null;

    };

    match v {

        Value::Array(items) => {

            if matches!(items.first(), Some(Value::String(_))) {

                return Value::Null;

            }

            Value::Array(

                items

                    .iter()

                    .map(|i| resolve(data, i.as_i64().unwrap_or(-1), depth + 1))

                    .collect(),

            )

        }

        Value::Object(map) => Value::Object(

            map.iter()

                .map(|(k, i)| (k.clone(), resolve(data, i.as_i64().unwrap_or(-1), depth + 1)))

                .collect(),

        ),

        other => other.clone(),

    }

}



fn node_roots(json: &Value) -> Vec<Value> {

    let mut out = Vec::new();

    if let Some(nodes) = json.get("nodes").and_then(|n| n.as_array()) {

        for node in nodes {

            if let Some(data) = node.get("data").and_then(|d| d.as_array()) {

                out.push(resolve(data, 0, 0));

            }

        }

    }

    out

}



// ---------- market prices ----------



/// Returns (fish id, price, shiny price)

fn parse_market(text: &str) -> Result<Vec<(u32, f64, f64)>> {

    let json: Value = serde_json::from_str(text).context("response is not JSON")?;

    let root = node_roots(&json)

        .into_iter()

        .find(|r| r.get("prices").is_some())

        .ok_or_else(|| anyhow!("no 'prices' data found in response"))?;

    let prices = root["prices"]

        .as_object()

        .ok_or_else(|| anyhow!("'prices' is not an object"))?;



    let mut out = Vec::new();

    for (id, entry) in prices {

        let Ok(id) = id.parse::<u32>() else { continue };

        let Some(price) = entry.get("price").and_then(|v| v.as_f64()) else { continue };

        let shiny = entry.get("shiny").and_then(|v| v.as_f64()).unwrap_or(0.0);

        out.push((id, price, shiny));

    }

    Ok(out)

}




// ---------- fish names + price ranges (read from the site's script files) ----------



fn refresh_info(client: &Client) -> Result<()> {

    let base = Url::parse(MARKET_PAGE)?;

    let html = fetch_text(client, MARKET_PAGE, HTML_ACCEPT)?;



    let abs_re = Regex::new(r#"/_app/[A-Za-z0-9_./~-]+\.js"#)?;

    let rel_re = Regex::new(r#"["'](\.{1,2}/[A-Za-z0-9_./~-]+\.js)["']"#)?;

    let name_re = Regex::new(r#"\{id:(\d+),name:(?:`([^`]*)`|"([^"]*)"|'([^']*)'),rating:"#)?;

    let range_re = Regex::new(r"min:([\d.]+),avg:([\d.]+),max:([\d.]+)")?;



    let mut queue: Vec<Url> = abs_re

        .find_iter(&html)

        .filter_map(|m| base.join(m.as_str()).ok())

        .collect();

    let mut seen: HashSet<String> = HashSet::new();

    let mut found: BTreeMap<u32, FishInfo> = BTreeMap::new();



    while let Some(url) = queue.pop() {

        if seen.len() >= 250 {

            break;

        }

        if !seen.insert(url.to_string()) {

            continue;

        }

        let Ok(text) = client.get(url.clone()).send().and_then(|r| r.text()) else {

            continue;

        };



        for c in name_re.captures_iter(&text) {

            let Ok(id) = c[1].parse::<u32>() else { continue };

            let name = [2usize, 3, 4]

                .iter()

                .find_map(|i| c.get(*i))

                .map(|m| m.as_str())

                .unwrap_or("")

                .replace("\\'", "'")

                .replace("\\\"", "\"");

            let end = c.get(0).unwrap().end();

            let tail = tail_of(&text, end, 300);

            let tail = tail.split("{id:").next().unwrap_or(tail);

            let (mut mn, mut av, mut mx) = (None, None, None);

            if let Some(r) = range_re.captures(tail) {

                mn = r[1].parse().ok();

                av = r[2].parse().ok();

                mx = r[3].parse().ok();

            }

            if !name.is_empty() {

                found.insert(id, FishInfo { name, min: mn, avg: av, max: mx });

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



    let n = found.len();

    if n < 50 {

        bail!("only found {n} fish in the site's scripts; the site layout may have changed");

    }



    let mut info: InfoStore = load_json(INFO_FILE);

    for (id, fi) in found {

        info.fish.insert(id, fi);

    }

    info.updated = Local::now().format("%Y-%m-%d").to_string();

    save_json(INFO_FILE, &info)?;

    println!("fish info refreshed: {n} fish found in {} files", seen.len());

    Ok(())

}



/// Refresh names/ranges if they are a week old, or a new fish appeared (at most once a day).

fn refresh_info_if_needed(client: &Client, prices: &[(u32, f64, f64)]) -> Result<()> {

    let info: InfoStore = load_json(INFO_FILE);

    let today = Local::now().date_naive();

    let age_days = chrono::NaiveDate::parse_from_str(&info.updated, "%Y-%m-%d")

        .map(|d| (today - d).num_days())

        .unwrap_or(i64::MAX);

    let missing = prices.iter().any(|(id, _, _)| !info.fish.contains_key(id));

    if age_days >= 7 || (missing && age_days >= 1) {

        refresh_info(client)

    } else {

        Ok(())

    }

}



// ---------- output ----------



fn build_rows(store: &Store) -> Vec<Row> {

    let info: InfoStore = load_json(INFO_FILE);

    let mut rows: Vec<Row> = store

        .fish

        .iter()

        .map(|(id, p)| {

            let fi = info.fish.get(id);

            Row {

                id: *id,

                name: fi

                    .map(|f| f.name.clone())

                    .unwrap_or_else(|| format!("Fish #{id}")),

                min: fi.and_then(|f| f.min).unwrap_or(p.min),

                avg: fi.and_then(|f| f.avg),

                max: fi.and_then(|f| f.max).unwrap_or(p.max),

                latest: p.last_price,

                shiny: p.last_shiny,

            }

        })

        .collect();

    rows.sort_by(|a, b| {

        a.name

            .to_lowercase()

            .cmp(&b.name.to_lowercase())

            .then(a.id.cmp(&b.id))

    });

    rows

}



fn write_html_file(rows: &[Row], updated: &str) -> Result<()> {

    let data: Vec<Value> = rows

        .iter()

        .map(|r| {

            serde_json::json!({

                "id": r.id,

                "name": r.name,

                "min": r.min,

                "avg": r.avg,

                "max": r.max,

                "latest": r.latest,

                "shiny": r.shiny

            })

        })

        .collect();

    let data = serde_json::to_string(&data)?.replace("</", "<\\/");

    let page = PAGE.replace("__UPDATED__", updated).replace("__DATA__", &data);

    fs::create_dir_all("docs")?;

    fs::write(HTML_FILE, page)?;

    Ok(())

}



fn write_text_file(store: &Store) -> Result<()> {

    let rows = build_rows(store);



    let mut s = String::new();

    s.push_str(&format!("Last updated: {}  ({} fish)\n\n", store.last_fetch, rows.len()));

    s.push_str(&format!(

        "{:<32} {:>6} {:>8} {:>8} {:>8} {:>8}\n",

        "Fish", "ID", "Min", "Avg", "Max", "Today"

    ));

    s.push_str(&"-".repeat(75));

    s.push('\n');

    for r in &rows {

        let avg = r.avg.map(|a| a.to_string()).unwrap_or_else(|| "-".to_string());

        s.push_str(&format!(

            "{:<32} {:>6} {:>8} {:>8} {:>8} {:>8}\n",

            r.name, r.id, r.min, avg, r.max, r.latest

        ));

    }

    fs::write(TEXT_FILE, s)?;

    write_html_file(&rows, &store.last_fetch)?;

    Ok(())

}



fn run_update(text: &str) -> Result<usize> {

    let prices = parse_market(text)?;

    if prices.is_empty() {

        bail!("no prices found in response");

    }



    let today = Local::now().format("%Y-%m-%d").to_string();

    let mut store = load_store();



    for (id, price, shiny) in &prices {

        store

            .fish

            .entry(*id)

            .and_modify(|p| {

                p.min = p.min.min(*price);

                p.max = p.max.max(*price);

                p.last_price = *price;

                p.last_shiny = *shiny;

                p.last_seen = today.clone();

            })

            .or_insert(FishPrice {

                min: *price,

                max: *price,

                last_price: *price,

                last_shiny: *shiny,

                last_seen: today.clone(),

            });

    }

    store.last_fetch = today;



    save_json(DATA_FILE, &store)?;

    write_text_file(&store)?;

    Ok(prices.len())

}



fn update_from_web() -> Result<usize> {

    let client = make_client()?;

    let text = fetch_text(&client, MARKET_URL, JSON_ACCEPT)?;

    let prices = parse_market(&text)?;

    if let Err(e) = refresh_info_if_needed(&client, &prices) {

        eprintln!("could not refresh fish names/ranges: {e:#}");

    }

    run_update(&text)

}



fn main() {

    let args: Vec<String> = std::env::args().collect();

    let flag = |n: &str| args.iter().any(|a| a == n);

    let value = |n: &str| {

        args.iter()

            .position(|a| a == n)

            .and_then(|i| args.get(i + 1))

            .cloned()

    };



    // --file market.json : parse a saved copy of the __data.json, then exit

    if let Some(path) = value("--file") {

        let result = fs::read_to_string(&path)

            .with_context(|| format!("could not read {path}"))

            .and_then(|t| run_update(&t));

        match result {

            Ok(n) => println!("updated {n} fish from {path}"),

            Err(e) => eprintln!("update failed: {e:#}"),

        }

        return;

    }



    // --info : refresh fish names and price ranges from the site now, then exit

    if flag("--info") {

        let result = make_client()

            .and_then(|c| refresh_info(&c))

            .and_then(|_| write_text_file(&load_store()));

        if let Err(e) = result {

            eprintln!("info refresh failed: {e:#}");

        }

        return;

    }



    let once = flag("--once");

    let force = flag("--force");



    loop {

        let today = Local::now().format("%Y-%m-%d").to_string();

        if force || load_store().last_fetch != today {

            match update_from_web() {

                Ok(n) => println!("[{today}] updated {n} fish"),

                Err(e) => {

                    eprintln!("[{today}] update failed: {e:#}");

                    if once {

                        std::process::exit(1);

                    }

                }

            }

        }

        if once {

            break;

        }

        thread::sleep(CHECK_EVERY);

    }

}

