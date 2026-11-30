use std::{collections::BTreeMap, fs, thread, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, REFERER, USER_AGENT};
use scraper::{Html, Selector};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

const MARKET_URL: &str = "https://www.fishao.net/wiki/market/__data.json";
const FISH_URL: &str = "https://www.fishao.net/wiki/fish"; // + /{id}
const DATA_FILE: &str = "fish_data.json";
const NAMES_FILE: &str = "fish_names.json";
const TEXT_FILE: &str = "fish_prices.txt";
const HTML_FILE: &str = "docs/index.html";
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

const JSON_ACCEPT: &str = "application/json,text/plain,*/*";
const HTML_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

const PAGE: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Fishao Market Prices</title>
<style>
:root{color-scheme:light dark;--bg:#fff;--fg:#1a1a1a;--muted:#666;--line:#ddd;--low:#1a7f37;--high:#b42318}
@media (prefers-color-scheme:dark){:root{--bg:#14171a;--fg:#e6e6e6;--muted:#9aa0a6;--line:#2c3237;--low:#4ade80;--high:#f87171}}
body{font:15px system-ui,sans-serif;background:var(--bg);color:var(--fg);margin:0 auto;padding:16px;max-width:900px}
h1{font-size:20px;margin:0 0 4px}
.sub{color:var(--muted);margin-bottom:12px}
input{width:100%;box-sizing:border-box;padding:8px 10px;font-size:15px;margin-bottom:12px;border:1px solid var(--line);border-radius:6px;background:transparent;color:inherit}
table{border-collapse:collapse;width:100%}
th,td{padding:6px 8px;border-bottom:1px solid var(--line);text-align:right;white-space:nowrap}
th:first-child,td:first-child{text-align:left;white-space:normal}
th{cursor:pointer;position:sticky;top:0;background:var(--bg);user-select:none}
.low{color:var(--low);font-weight:600}.high{color:var(--high);font-weight:600}
.id{color:var(--muted)}
.wrap{overflow-x:auto}
</style></head><body>
<h1>Fishao Market Prices</h1>
<div class="sub">Updated __UPDATED__ &middot; <span id="count"></span> &middot; green = lowest seen, red = highest seen</div>
<input id="q" placeholder="Search fish..." autofocus>
<div class="wrap"><table><thead><tr>
<th data-k="name">Fish</th><th data-k="min">Min</th><th data-k="max">Max</th><th data-k="latest">Today</th><th data-k="shiny">Shiny</th>
</tr></thead><tbody id="rows"></tbody></table></div>
<script>
const DATA = __DATA__;
let key = "name", dir = 1;
const rows = document.getElementById("rows");
const q = document.getElementById("q");
function esc(s){return String(s).replace(/[&<>"]/g, c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;"}[c]));}
function render() {
  const term = q.value.trim().toLowerCase();
  const list = DATA.filter(f => !term || f.name.toLowerCase().includes(term) || String(f.id) === term);
  list.sort((a, b) => {
    const x = a[key], y = b[key];
    return (typeof x === "string" ? x.localeCompare(y) : x - y) * dir;
  });
  document.getElementById("count").textContent = list.length + " fish";
  rows.innerHTML = list.map(f => {
    const cls = f.min === f.max ? "" : f.latest === f.min ? "low" : f.latest === f.max ? "high" : "";
    const idTag = f.name.includes("#" + f.id) ? "" : ' <span class="id">#' + f.id + '</span>';
    return "<tr><td>" + esc(f.name) + idTag + "</td><td>" + f.min + "</td><td>" + f.max +
      '</td><td class="' + cls + '">' + f.latest + "</td><td>" + f.shiny + "</td></tr>";
  }).join("");
}
q.addEventListener("input", render);
document.querySelectorAll("th").forEach(th => th.addEventListener("click", () => {
  const k = th.dataset.k;
  dir = key === k ? -dir : 1; key = k; render();
}));
render();
</script></body></html>"##;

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

    // Pick up any session cookies first, like a real visit would.
    let _ = client.get("https://www.fishao.net/").send();
    Ok(client)
}

fn fetch_text(client: &Client, url: &str, accept: &str) -> Result<String> {
    let resp = client
        .get(url)
        .header(ACCEPT, accept)
        .header(REFERER, "https://www.fishao.net/wiki/market")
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

// ---------- SvelteKit "devalue" decoding ----------
// __data.json stores values in a flat array; objects/arrays hold INDEXES into it.

fn resolve(data: &[Value], idx: i64, depth: u32) -> Value {
    if idx < 0 {
        return if idx == -6 {
            Value::from(0)
        } else {
            Value::Null
        };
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
                .map(|(k, i)| {
                    (
                        k.clone(),
                        resolve(data, i.as_i64().unwrap_or(-1), depth + 1),
                    )
                })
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

// ---------- market parsing ----------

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
        let Some(price) = entry.get("price").and_then(|v| v.as_f64()) else {
            continue;
        };
        let shiny = entry.get("shiny").and_then(|v| v.as_f64()).unwrap_or(0.0);
        out.push((id, price, shiny));
    }
    Ok(out)
}

// ---------- fish names (read from each fish page's HTML) ----------

fn clean_text(s: String) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns (first <h1> text, <title> text) of a page.
fn page_texts(html: &str) -> (Option<String>, Option<String>) {
    let doc = Html::parse_document(html);
    let grab = |sel: &str| {
        let s = Selector::parse(sel).unwrap();
        doc.select(&s)
            .next()
            .map(|el| clean_text(el.text().collect::<Vec<_>>().join(" ")))
            .filter(|t| !t.is_empty())
    };
    (grab("h1"), grab("title"))
}

fn extract_name(html: &str) -> Result<String> {
    let (h1, title) = page_texts(html);
    if let Some(h) = h1 {
        return Ok(h);
    }
    if let Some(mut t) = title {
        for sep in [" - ", " | ", " – ", " — "] {
            if let Some((a, _)) = t.split_once(sep) {
                t = a.trim().to_string();
            }
        }
        if !t.is_empty() {
            return Ok(t);
        }
    }
    Err(anyhow!("no <h1> or <title> found on fish page"))
}

fn fill_names(client: &Client) -> Result<()> {
    let store = load_store();
    let mut names: BTreeMap<u32, String> = load_json(NAMES_FILE);
    let missing: Vec<u32> = store
        .fish
        .keys()
        .filter(|id| !names.contains_key(id))
        .copied()
        .collect();
    println!("{} fish names to look up", missing.len());

    let mut fails = 0;
    for (n, id) in missing.iter().enumerate() {
        let url = format!("{FISH_URL}/{id}");
        match fetch_text(client, &url, HTML_ACCEPT).and_then(|t| extract_name(&t)) {
            Ok(name) => {
                println!("{id} -> {name}");
                names.insert(*id, name);
                fails = 0;
            }
            Err(e) => {
                eprintln!("{id}: {e:#}");
                fails += 1;
                if fails >= 5 {
                    eprintln!("too many failures in a row, stopping");
                    break;
                }
            }
        }
        if n % 20 == 19 {
            save_json(NAMES_FILE, &names)?;
        }
        thread::sleep(Duration::from_millis(700));
    }
    save_json(NAMES_FILE, &names)?;
    write_text_file(&store)?;
    Ok(())
}

/// --dumpname 46 : show what the name lookup sees for one fish
fn dump_name(client: &Client, id: u32) -> Result<()> {
    let html = fetch_text(client, &format!("{FISH_URL}/{id}"), HTML_ACCEPT)?;
    let (h1, title) = page_texts(&html);
    println!("h1:    {:?}", h1);
    println!("title: {:?}", title);
    println!("name:  {:?}", extract_name(&html).ok());
    Ok(())
}

/// --dump 46 : print decoded __data.json of one fish page
fn dump_fish(client: &Client, id: u32) -> Result<()> {
    let text = fetch_text(client, &format!("{FISH_URL}/{id}/__data.json"), JSON_ACCEPT)?;
    let json: Value = serde_json::from_str(&text)?;
    let pretty = serde_json::to_string_pretty(&Value::Array(node_roots(&json)))?;
    println!("{}", pretty.chars().take(4000).collect::<String>());
    Ok(())
}

// ---------- output + update ----------

fn write_html_file(store: &Store) -> Result<()> {
    let names: BTreeMap<u32, String> = load_json(NAMES_FILE);
    let rows: Vec<Value> = store
        .fish
        .iter()
        .map(|(id, p)| {
            let name = names
                .get(id)
                .cloned()
                .unwrap_or_else(|| format!("Fish #{id}"));
            serde_json::json!({
                "id": id,
                "name": name,
                "min": p.min,
                "max": p.max,
                "latest": p.last_price,
                "shiny": p.last_shiny
            })
        })
        .collect();
    let data = serde_json::to_string(&rows)?.replace("</", "<\\/");
    let page = PAGE
        .replace("__UPDATED__", &store.last_fetch)
        .replace("__DATA__", &data);
    fs::create_dir_all("docs")?;
    fs::write(HTML_FILE, page)?;
    Ok(())
}

fn write_text_file(store: &Store) -> Result<()> {
    let names: BTreeMap<u32, String> = load_json(NAMES_FILE);

    let mut rows: Vec<(String, u32, &FishPrice)> = store
        .fish
        .iter()
        .map(|(id, p)| {
            let name = names
                .get(id)
                .cloned()
                .unwrap_or_else(|| format!("Fish #{id}"));
            (name, *id, p)
        })
        .collect();
    rows.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then(a.1.cmp(&b.1))
    });

    let mut s = String::new();
    s.push_str(&format!(
        "Last updated: {}  ({} fish)\n\n",
        store.last_fetch,
        rows.len()
    ));
    s.push_str(&format!(
        "{:<32} {:>6} {:>10} {:>10} {:>10}\n",
        "Fish", "ID", "Min", "Max", "Latest"
    ));
    s.push_str(&"-".repeat(72));
    s.push('\n');
    for (name, id, p) in rows {
        s.push_str(&format!(
            "{:<32} {:>6} {:>10} {:>10} {:>10}\n",
            name, id, p.min, p.max, p.last_price
        ));
    }
    fs::write(TEXT_FILE, s)?;
    write_html_file(store)?;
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

    // --dumpname 46 : check what the name lookup sees for one fish
    if let Some(id) = value("--dumpname").and_then(|v| v.parse::<u32>().ok()) {
        if let Err(e) = make_client().and_then(|c| dump_name(&c, id)) {
            eprintln!("dumpname failed: {e:#}");
        }
        return;
    }

    // --dump 46 : print decoded data of one fish page
    if let Some(id) = value("--dump").and_then(|v| v.parse::<u32>().ok()) {
        if let Err(e) = make_client().and_then(|c| dump_fish(&c, id)) {
            eprintln!("dump failed: {e:#}");
        }
        return;
    }

    // --names : look up names for fish that don't have one yet (one-time, slow)
    if flag("--names") {
        if let Err(e) = make_client().and_then(|c| fill_names(&c)) {
            eprintln!("name lookup failed: {e:#}");
        }
        return;
    }

    let once = flag("--once");
    let force = flag("--force");

    loop {
        let today = Local::now().format("%Y-%m-%d").to_string();
        if force || load_store().last_fetch != today {
            let result = make_client()
                .and_then(|c| fetch_text(&c, MARKET_URL, JSON_ACCEPT))
                .and_then(|t| run_update(&t));
            match result {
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
