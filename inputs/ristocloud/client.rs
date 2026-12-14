//! RistoCloud (`mensa-normale.cloud`) menu client.
//!
//! `get_menu(link)` fetches the page, parses today's lunch/dinner dishes and
//! returns their nutrition as JSON:
//!
//! ```ignore
//! let menu = get_menu("https://mensa-normale.cloud")?;
//! ```
//!
//! Required crates: `reqwest` (blocking), `dom_query`, `serde_json`, `regex`.

use dom_query::Document;
use regex::{Captures, Regex};
use reqwest::blocking::Client;
use serde_json::{json, Deserializer, Value};
use std::sync::OnceLock;

const USER_AGENT: &str = "RistoMacro/0.1";
const COURSE_BY_CLASS: &[(&str, &str)] = &[
    ("dt_1", "primo"),
    ("dt_2", "secondo"),
    ("dt_4", "contorno"),
    ("dt_6", "dessert"),
    ("dt_9", "bevanda"),
];
const COURSE_KEYWORDS: &[&str] = &[
    "primo",
    "primi",
    "secondo",
    "secondi",
    "contorno",
    "contorni",
    "antipasto",
    "antipasti",
    "frutta",
    "dolce",
    "dessert",
    "pizza",
    "pane",
    "bevanda",
    "acqua",
    "menu del giorno",
    "menu settimanale",
    "pranzo",
    "cena",
    "colazione",
];
const STOPWORDS: &[&str] = &[
    "home",
    "servizio",
    "area riservata",
    "italiano",
    "english",
    "menù",
    "menu",
    "mensa",
    "ristocloud",
    "ristorazione",
    "visualizza",
    "il menu del giorno",
    "torna alla home",
    "privacy",
    "cookie",
    "lun",
    "mar",
    "mer",
    "gio",
    "ven",
    "sab",
    "dom",
    "informazioni",
    "descrizione",
    "ingredienti",
    "allergeni",
    "valori nutrizionali",
    "grammature",
    "porzione",
    "prezzo",
];
const NO_MENU_HINTS: &[&str] = &[
    "vacanze",
    "chiuso",
    "non disponibile",
    "non è disponibile",
    "nessun menu",
    "nessun menù",
    "buone feste",
    "week end",
    "weekend",
];

#[derive(Debug, Clone, PartialEq)]
pub enum RistoCloudError {
    Fetch(String),
    NoMenu(String),
    Parse(String),
}

impl std::fmt::Display for RistoCloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fetch(m) => write!(f, "fetch error: {m}"),
            Self::NoMenu(m) => write!(f, "no menu: {m}"),
            Self::Parse(m) => write!(f, "parse error: {m}"),
        }
    }
}

impl std::error::Error for RistoCloudError {}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Macros {
    kcal: f64,
    protein: f64,
    carbs: f64,
    fat: f64,
}

impl Macros {
    fn add(&mut self, o: Self) {
        self.kcal += o.kcal;
        self.protein += o.protein;
        self.carbs += o.carbs;
        self.fat += o.fat;
    }

    fn is_zero(&self) -> bool {
        self.kcal == 0.0 && self.protein == 0.0 && self.carbs == 0.0 && self.fat == 0.0
    }
}

#[derive(Debug, Clone, Default)]
struct Dish {
    name: String,
    course: String,
    image_url: String,
    url: String,
    macros: Macros,
}

impl Dish {
    fn to_json(&self) -> Value {
        let m = &self.macros;
        json!({
            "name": self.name,
            "course": self.course,
            "image_url": self.image_url,
            "kcal": m.kcal,
            "protein": m.protein,
            "carbs": m.carbs,
            "fat": m.fat,
        })
    }
}

// ---------------------------------------------------------------------------
// Regex helpers
// ---------------------------------------------------------------------------

fn rx(slot: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    slot.get_or_init(|| Regex::new(pattern).unwrap())
}

fn number_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(&R, r"(?i)(\d[\d.,]*)\s*([a-z]+)?")
}

fn nutrient_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(
        &R,
        r"(?i)\b(kcal|kcalorie|calorie|proteine|protein|carboidrati|carbohydrates|carbohydrate|grassi|fat)\b\s*[:：\-–—]?\s*(\d[\d.,]*)",
    )
}

fn script_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(
        &R,
        r"(?is)<(?:script|style|noscript)\b[^>]*>.*?</(?:script|style|noscript)>",
    )
}

fn block_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(
        &R,
        r"(?i)<(/?)(div|section|article|li|p|tr|h[1-6]|br|table|ul|ol|header|footer|td|th)\b[^>]*>",
    )
}

fn tag_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(&R, r"(?s)<[^>]*>")
}

fn entity_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(&R, r"&(#[xX][0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);")
}

// ---------------------------------------------------------------------------
// Number helpers
// ---------------------------------------------------------------------------

fn to_float(raw: &str) -> f64 {
    let t = raw.trim();
    let (comma, dot) = (t.rfind(','), t.rfind('.'));
    let t = match (comma, dot) {
        (Some(c), Some(d)) if c > d => t.replace('.', "").replace(',', "."),
        (Some(_), Some(_)) => t.replace(',', ""),
        (Some(_), None) => t.replace(',', "."),
        (None, Some(d)) if t.matches('.').count() > 1 || t.len() - d - 1 == 3 => t.replace('.', ""),
        _ => t.to_string(),
    };
    t.parse().unwrap_or(0.0)
}

fn parse_number(text: &str, unit: Option<&str>) -> f64 {
    let wanted: Vec<&str> = match unit {
        Some("g") => vec!["g", "gr"],
        Some(u) => vec![u],
        None => Vec::new(),
    };
    for caps in number_re().captures_iter(text) {
        let found = caps
            .get(2)
            .map_or(String::new(), |m| m.as_str().to_ascii_lowercase());
        if wanted.is_empty() || wanted.contains(&found.as_str()) {
            return to_float(&caps[1]);
        }
    }
    0.0
}

fn json_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => to_float(s),
        _ => 0.0,
    }
}

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn boundary_after(text: &str) -> bool {
    text.chars().next().is_none_or(|c| !is_word(c))
}

fn clean(text: &str) -> String {
    text.trim_matches(|c: char| c.is_whitespace() || "·•-–—:;.".contains(c))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_entities(text: &str) -> String {
    entity_re()
        .replace_all(text, |c: &Captures| {
            let entity = &c[1];
            match entity.to_ascii_lowercase().as_str() {
                "nbsp" => " ".to_string(),
                "amp" => "&".to_string(),
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "quot" => "\"".to_string(),
                "apos" => "'".to_string(),
                _ => {
                    let code = entity
                        .strip_prefix("#x")
                        .or_else(|| entity.strip_prefix("#X"))
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()));
                    code.and_then(char::from_u32)
                        .map_or_else(|| c[0].to_string(), |ch| ch.to_string())
                }
            }
        })
        .into_owned()
}

fn text_lines(html: &str) -> Vec<String> {
    let text = script_re().replace_all(html, " ");
    let text = block_re().replace_all(&text, "\n");
    let text = tag_re().replace_all(&text, " ");
    decode_entities(&text)
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect()
}

fn course_match(line: &str) -> Option<String> {
    let line = line.trim_start().to_ascii_lowercase();
    COURSE_KEYWORDS
        .iter()
        .find(|k| line.starts_with(**k) && boundary_after(&line[k.len()..]))
        .map(|k| (*k).to_string())
}

fn is_portion(line: &str) -> bool {
    let line = line.trim_start().to_ascii_lowercase();
    ["porzione", "grammatura", "grammature", "dose"]
        .iter()
        .any(|k| line.starts_with(k) && boundary_after(&line[k.len()..]))
}

fn dish_name(line: &str) -> Option<String> {
    let name = clean(line);
    let len = name.chars().count();
    let valid = (3..=80).contains(&len)
        && name.chars().any(char::is_alphabetic)
        && !STOPWORDS.contains(&name.to_lowercase().as_str())
        && course_match(&name).is_none()
        && !is_portion(&name)
        && !nutrient_re().is_match(&name);
    valid.then_some(name)
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

fn walk_json(value: &Value, out: &mut Vec<Dish>) {
    match value {
        Value::Object(map) => {
            let name = [
                "nome",
                "name",
                "pietanza",
                "title",
                "descrizione",
                "descrizione_pietanza",
            ]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
            let nutrition = [
                "valori_nutrizionali",
                "valoriNutrizionali",
                "nutrition",
                "nutrizionali",
                "macros",
            ]
            .iter()
            .find_map(|k| map.get(*k))
            .filter(|v| v.is_object())
            .or_else(|| map.contains_key("kcal").then_some(value));
            if let (Some(name), Some(n)) = (name, nutrition) {
                if n.get("kcal").is_some() {
                    let course = ["portata", "course", "categoria", "tipologia"]
                        .iter()
                        .find_map(|k| map.get(*k).and_then(Value::as_str))
                        .unwrap_or("")
                        .to_string();
                    out.push(Dish {
                        name: name.to_string(),
                        course,
                        macros: Macros {
                            kcal: json_number(n.get("kcal")),
                            protein: json_number(n.get("proteine").or_else(|| n.get("protein"))),
                            carbs: json_number(n.get("carboidrati").or_else(|| n.get("carbs"))),
                            fat: json_number(n.get("grassi").or_else(|| n.get("fat"))),
                        },
                        ..Dish::default()
                    });
                }
            }
            for child in map.values() {
                if child.is_object() || child.is_array() {
                    walk_json(child, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| walk_json(item, out)),
        _ => {}
    }
}

fn parse_json(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let start = text.find(['{', '['])?;
    Deserializer::from_str(&text[start..])
        .into_iter::<Value>()
        .next()?
        .ok()
}

fn from_json(html: &str) -> Vec<Dish> {
    let doc = Document::from(html);
    for script in doc.select("script").iter() {
        let text = script.text().to_string();
        let Some(value) = parse_json(&text) else {
            continue;
        };
        let mut dishes = Vec::new();
        walk_json(&value, &mut dishes);
        if !dishes.is_empty() {
            return dedup(dishes, false);
        }
    }
    Vec::new()
}

fn from_cards(html: &str, base: &str) -> Vec<Dish> {
    let doc = Document::from(html);
    let mut dishes = Vec::new();
    for card in doc
        .select("div.cbp-item.cbp-l-grid-masonry-projects")
        .iter()
    {
        let name = clean(&card.select(".cbp-l-grid-masonry-projects-title").text());
        let course = COURSE_BY_CLASS
            .iter()
            .find(|(class, _)| card.has_class(class))
            .map_or("", |(_, course)| *course);
        let url = card
            .select("a.cbp-singlePage")
            .attr("href")
            .unwrap_or_default()
            .to_string();
        if name.is_empty() || course.is_empty() || url.is_empty() {
            continue;
        }
        let image = card
            .select("img")
            .attr("src")
            .unwrap_or_default()
            .to_string();
        dishes.push(Dish {
            name,
            course: course.to_string(),
            image_url: resolve(base, &image),
            url,
            macros: Macros {
                kcal: parse_number(&card.select(".cal_label").text(), Some("kcal")),
                ..Macros::default()
            },
        });
    }
    dedup(dishes, true)
}

fn parse_detail(html: &str) -> Macros {
    let doc = Document::from(html);
    let mut macros = Macros::default();
    for row in doc.select(".valori_nutrizionali_piatto tr").iter() {
        let label = row.select("th").text().to_lowercase();
        let value = row
            .select("td")
            .iter()
            .last()
            .map(|td| td.text().to_string())
            .unwrap_or_default();
        match label.trim() {
            "energia" => macros.kcal = parse_number(&value, Some("kcal")),
            "grassi" => macros.fat = parse_number(&value, Some("g")),
            "carboidrati" => macros.carbs = parse_number(&value, Some("g")),
            "proteine" => macros.protein = parse_number(&value, Some("g")),
            _ => {}
        }
    }
    macros
}

fn from_text(html: &str) -> Vec<Dish> {
    let lines = text_lines(html);
    let mut course = String::new();
    let mut dishes: Vec<Dish> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(found) = course_match(line) {
            course = found;
            continue;
        }
        let mut macros = Macros::default();
        for caps in nutrient_re().captures_iter(line) {
            let value = to_float(&caps[2]);
            let name = caps[1].to_ascii_lowercase();
            if name.starts_with("kcal") || name == "calorie" {
                macros.kcal = value;
            } else if name.starts_with("prote") {
                macros.protein = value;
            } else if name.starts_with("carb") {
                macros.carbs = value;
            } else if name.starts_with("grass") || name == "fat" {
                macros.fat = value;
            }
        }
        if macros.is_zero() {
            continue;
        }
        let low = i.saturating_sub(5);
        let name = (low..i)
            .rev()
            .find_map(|j| dish_name(&lines[j]))
            .or_else(|| dish_name(line));
        let Some(name) = name else { continue };
        if let Some(dish) = dishes
            .iter_mut()
            .find(|d| d.name.eq_ignore_ascii_case(&name))
        {
            dish.macros.add(macros);
            if dish.course.is_empty() {
                dish.course = course.clone();
            }
        } else {
            dishes.push(Dish {
                name,
                course: course.clone(),
                macros,
                ..Dish::default()
            });
        }
    }
    dishes
}

fn dedup(dishes: Vec<Dish>, by_url: bool) -> Vec<Dish> {
    let mut unique: Vec<Dish> = Vec::new();
    for dish in dishes {
        let duplicate = unique.iter().any(|d| {
            d.name == dish.name && d.course == dish.course && (!by_url || d.url == dish.url)
        });
        if !duplicate {
            unique.push(dish);
        }
    }
    unique
}

// ---------------------------------------------------------------------------
// Transport + public API
// ---------------------------------------------------------------------------

fn resolve(base: &str, relative: &str) -> String {
    if relative.is_empty() {
        return String::new();
    }
    reqwest::Url::parse(base)
        .and_then(|url| url.join(relative))
        .map_or_else(|_| relative.to_string(), |url| url.to_string())
}

fn menu_url(link: &str) -> String {
    let link = link.trim();
    if link.starts_with("file://") || std::path::Path::new(link).is_file() || link.contains("/menu")
    {
        link.to_string()
    } else {
        format!("{}/menu", link.trim_end_matches('/'))
    }
}

fn load(client: &Client, url: &str) -> Result<String, RistoCloudError> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read_to_string(path).map_err(|e| RistoCloudError::Fetch(e.to_string()));
    }
    if !url.contains("://") && std::path::Path::new(url).is_file() {
        return std::fs::read_to_string(url).map_err(|e| RistoCloudError::Fetch(e.to_string()));
    }
    let fail = |e: reqwest::Error| RistoCloudError::Fetch(e.to_string());
    client
        .get(url)
        .send()
        .map_err(fail)?
        .error_for_status()
        .map_err(fail)?
        .text()
        .map_err(fail)
}

/// Fetch the menu behind `link` (today's lunch and dinner) and return JSON:
/// `{ "link", "source", "dishes": [{ name, course, image_url, kcal, protein,
/// carbs, fat }], "total": { kcal, protein, carbs, fat } }`.
pub fn get_menu(link: &str) -> Result<Value, RistoCloudError> {
    let url = menu_url(link);
    let client = Client::builder()
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| RistoCloudError::Fetch(e.to_string()))?;
    let html = load(&client, &url)?;

    let mut dishes = from_json(&html);
    let mut source = "json";

    if dishes.is_empty() {
        let mut cards = from_cards(&html, &url);
        if !cards.is_empty() {
            for dish in &mut cards {
                let details = load(&client, &resolve(&url, &dish.url)).map(|h| parse_detail(&h));
                if let Ok(macros) = details {
                    if macros.kcal > 0.0 {
                        dish.macros = macros;
                    }
                }
            }
            dishes = cards;
            source = "cards";
        }
    }

    if dishes.is_empty() {
        dishes = from_text(&html);
        source = "html";
    }

    if dishes.is_empty() {
        let lower = html.to_lowercase();
        return match NO_MENU_HINTS.iter().find(|hint| lower.contains(**hint)) {
            Some(hint) => Err(RistoCloudError::NoMenu(format!(
                "No menu available: {hint}"
            ))),
            None => Err(RistoCloudError::Parse(
                "Menu page fetched but no dishes found".to_string(),
            )),
        };
    }

    let mut total = Macros::default();
    for dish in &dishes {
        total.add(dish.macros);
    }

    Ok(json!({
        "link": url,
        "source": source,
        "dishes": dishes.iter().map(Dish::to_json).collect::<Vec<_>>(),
        "total": {
            "kcal": total.kcal,
            "protein": total.protein,
            "carbs": total.carbs,
            "fat": total.fat,
        },
    }))
}
