//! Job Agent (Rust)
//! 1. Groq web search across LinkedIn, Naukri, Indeed, Foundit, Instahyre, Glassdoor, Hirist and company sites
//! 2. Free Remotive remote jobs
//!    plus company career sites read directly: Workday sites and BCG
//! 3. Merge with the previous run (from your live GitHub Pages site), drop dead links and old jobs
//! 4. Score new jobs against your profile (keywords + Groq AI)
//! 5. Write cover letters for the best new jobs
//! 6. Save site/jobs.json for the dashboard

use anyhow::{anyhow, Result};
use chrono::{Datelike, Duration, NaiveDate, Timelike, Utc};
use chrono_tz::Asia::Kolkata;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::sync::Mutex;
use std::hash::{Hash, Hasher};
use std::time::Duration as StdDuration;

// ---------------- Data ----------------

#[derive(Deserialize)]
struct Profile {
    name: String,
    email: String,
    /// Optional. Left empty, no phone number appears in cover letters (they're public on the dashboard).
    #[serde(default)]
    phone: String,
    experience_years: f32,
    summary: String,
    searches: Vec<String>,
    core_skills: Vec<String>,
    ai_skills: Vec<String>,
    good_titles: Vec<String>,
    good_locations: Vec<String>,
    domain_bonus: Vec<String>,
    exclude: Vec<String>,
    remotive_searches: Vec<String>,
    /// RSS / Atom feeds, e.g. Google Alerts set to "Deliver to: RSS feed"
    #[serde(default)]
    alert_feeds: Vec<String>,
    /// Company career sites on Workday (*.myworkdayjobs.com). Free, uses no AI tokens.
    #[serde(default)]
    workday_sites: Vec<WorkdaySite>,
    /// Keywords searched on every Workday site
    #[serde(default = "default_workday_searches")]
    workday_searches: Vec<String>,
    /// Most job detail pages to open per Workday site per run (keeps request counts polite)
    #[serde(default = "default_workday_details")]
    workday_max_details_per_site: usize,
    /// BCG's careers site. Free, uses no AI tokens to find jobs. Leave out to switch it off.
    #[serde(default)]
    bcg: Option<BcgConfig>,
    /// Starting value of the dashboard's Min score slider
    #[serde(default = "default_min_score")]
    dashboard_min_score: i64,
    /// Drop jobs whose title/summary mention none of core_skills or ai_skills
    #[serde(default = "default_true")]
    require_skill_match: bool,
    remote_allowed_locations: Vec<String>,
    keep_days: i64,
    max_ai_scores_per_run: usize,
    max_cover_letters_per_run: usize,
    min_score_for_cover_letter: i64,
    #[serde(default = "default_searches_per_run")]
    searches_per_run: usize,
    /// Drop jobs posted more than this many days ago
    #[serde(default = "default_max_post_age")]
    max_post_age_days: i64,
}

#[derive(Deserialize, Clone)]
struct WorkdaySite {
    /// Shown on the dashboard; taken from the URL when left out
    #[serde(default)]
    company: String,
    /// The careers page, e.g. https://novartis.wd3.myworkdayjobs.com/Novartis_Careers
    url: String,
    /// Extra places accepted for this company only, on top of good_locations (e.g. ["netherlands"])
    #[serde(default)]
    locations: Vec<String>,
}

/// BCG lists every open job in its public sitemap: the job link holds the title and usually the place
#[derive(Deserialize, Clone)]
struct BcgConfig {
    #[serde(default = "default_bcg_sitemap")]
    sitemap: String,
    /// Keep jobs whose link names one of these places, e.g. ["amsterdam", "netherlands"]
    places: Vec<String>,
    /// ...and whose title has one of these words
    titles: Vec<String>,
    /// ...and none of these
    #[serde(default)]
    skip_titles: Vec<String>,
    /// Most new job pages to open per run; the rest are picked up by the next run
    #[serde(default = "default_workday_details")]
    max_details: usize,
}

fn default_bcg_sitemap() -> String {
    "https://careers.bcg.com/global/en/sitemap_index.xml".into()
}

fn default_workday_searches() -> Vec<String> {
    vec!["machine learning".into(), "generative ai".into(), "llm".into()]
}

fn default_workday_details() -> usize {
    12
}

fn default_true() -> bool {
    true
}

fn default_min_score() -> i64 {
    40
}

fn default_max_post_age() -> i64 {
    10
}

fn default_searches_per_run() -> usize {
    2
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Job {
    id: String,
    title: String,
    company: String,
    location: String,
    url: String,
    source: String,
    #[serde(default)]
    posted: String,
    #[serde(default)]
    summary: String,
    /// Passed the skill check on its title or full description, even if the shortened summary names no skill
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skill_match: bool,
    #[serde(default)]
    salary: String,
    #[serde(default)]
    score: i64,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    missing: Vec<String>,
    #[serde(default)]
    ai: bool,
    #[serde(default)]
    first_seen: String,
    #[serde(default)]
    last_seen: String,
    #[serde(default)]
    recruiter_email: String,
    #[serde(default)]
    cover_subject: String,
    #[serde(default)]
    cover_letter: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct RunLog {
    at: String,
    found: usize,
    new: usize,
    total: usize,
}

#[derive(Serialize, Deserialize, Default)]
struct Db {
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    next_runs_ist: Vec<String>,
    #[serde(default)]
    ai_enabled: bool,
    #[serde(default)]
    max_post_age_days: i64,
    #[serde(default)]
    dashboard_min_score: i64,
    #[serde(default)]
    jobs: Vec<Job>,
    #[serde(default)]
    runs: Vec<RunLog>,
}

// ---------------- Helpers ----------------

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn job_id(url: &str) -> String {
    let norm = url.trim().trim_end_matches('/').to_lowercase();
    let norm = norm.split('#').next().unwrap_or(&norm).to_string();
    let mut h = DefaultHasher::new();
    norm.hash(&mut h);
    format!("{:x}", h.finish())
}

fn source_from_url(url: &str) -> String {
    let u = url.to_lowercase();
    let map = [
        ("linkedin.com/posts", "LinkedIn post"),
        ("linkedin.com/feed", "LinkedIn post"),
        ("linkedin.", "LinkedIn"),
        ("naukri.", "Naukri"),
        ("indeed.", "Indeed"),
        ("foundit.", "Foundit"),
        ("monster", "Foundit (Monster)"),
        ("apna.co", "Apna"),
        ("freshersworld", "Freshersworld"),
        ("google.com/search", "Google Jobs"),
        ("instahyre.", "Instahyre"),
        ("glassdoor.", "Glassdoor"),
        ("hirist.", "Hirist"),
        ("wellfound.", "Wellfound"),
        ("turing.com", "Turing"),
        ("uplers.", "Uplers"),
        ("arc.dev", "Arc.dev"),
        ("weworkremotely.", "We Work Remotely"),
        ("himalayas.app", "Himalayas"),
        ("remoteok.", "RemoteOK"),
        ("cutshort.", "Cutshort"),
        ("iimjobs.", "iimjobs"),
        ("shine.", "Shine"),
        ("timesjobs.", "TimesJobs"),
        ("remotive.", "Remotive"),
        ("greenhouse.io", "Company site"),
        ("lever.co", "Company site"),
        ("workday", "Company site"),
    ];
    for (k, v) in map {
        if u.contains(k) {
            return v.to_string();
        }
    }
    "Company site".to_string()
}

fn strip_html(s: &str) -> String {
    let re = Regex::new(r"<[^>]+>").unwrap();
    let t = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let t = re.replace_all(&t, " ");
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    Regex::new(r" ([:,.!?;])").unwrap().replace_all(&t, "$1").to_string()
}

/// Pull the first {...} JSON object out of a model reply (handles ```json fences and extra text)
fn parse_json_loose(text: &str) -> Option<Value> {
    let t = Regex::new(r"(?s)<think>.*?</think>").unwrap().replace_all(text, "").to_string();
    let t = t.replace("```json", "").replace("```", "");
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str(&t[start..=end]).ok()
}

/// Removes Indian mobile numbers (e.g. "+91 90000 12345", "Phone: 9000012345") from text
fn scrub_phone(text: &str) -> String {
    let phone_re = Regex::new(r"(?i)(phone|mobile|mob|ph|tel)?\s*[:.-]?\s*(\+?91[\s-]*)?\b[6-9]\d{4}[\s-]?\d{5}\b").unwrap();
    if !phone_re.is_match(text) {
        return text.to_string();
    }
    let t = phone_re.replace_all(text, "").to_string();
    let t = Regex::new(r"\|\s*\|").unwrap().replace_all(&t, "|").to_string();
    let t = Regex::new(r",\s*,").unwrap().replace_all(&t, ",").to_string();
    Regex::new(r"(?m)^[\s,|\-]+$\n?").unwrap().replace_all(&t, "").trim().to_string()
}

fn has_word(text: &str, word: &str) -> bool {
    if word.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
        Regex::new(&format!(r"\b{}\b", regex::escape(word)))
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    } else {
        text.contains(word)
    }
}

fn valid_email(e: &str) -> bool {
    Regex::new(r"^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$")
        .unwrap()
        .is_match(e.trim())
}

fn find_email(text: &str) -> String {
    Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
        .unwrap()
        .find(text)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

// ---------------- Scoring ----------------

fn keyword_score(p: &Profile, j: &mut Job) {
    let text = format!("{} {} {}", j.title, j.summary, j.company).to_lowercase();
    let title = j.title.to_lowercase();
    let loc = j.location.to_lowercase();
    let core: Vec<&String> = p.core_skills.iter().filter(|s| has_word(&text, s)).collect();
    let ai: Vec<&String> = p.ai_skills.iter().filter(|s| has_word(&text, s)).collect();

    let mut score: i64 = 0;
    score += (core.len() as i64 * 6).min(30);
    score += (ai.len() as i64 * 8).min(30);
    if p.good_titles.iter().any(|t| title.contains(t.as_str())) {
        score += 15;
    }
    if p.good_locations.iter().any(|l| loc.contains(l.as_str()) || text.contains(l.as_str())) {
        score += 10;
    }
    if p.domain_bonus.iter().any(|d| has_word(&text, d)) {
        score += 5;
    }
    if let Some(c) = Regex::new(r"(\d{1,2})\s*(?:\+|-|to)?\s*(?:\d{1,2})?\s*\+?\s*(?:years|yrs)")
        .unwrap()
        .captures(&text)
    {
        let min: u32 = c[1].parse().unwrap_or(0);
        let min = min as f32;
        let exp = p.experience_years;
        if ((exp - 2.0).max(0.0)..=(exp + 1.5)).contains(&min) {
            score += 10;
        } else if min < (exp - 4.0).max(1.0) || min > exp + 3.0 {
            score -= 15;
        }
    }
    // Whole words only: "intern" must not hit "international" or "internal"
    if p.exclude.iter().any(|x| has_word(&text, &x.to_lowercase())) {
        score -= 50;
    }
    let matched: Vec<String> = core.iter().chain(ai.iter()).map(|s| s.to_string()).collect();
    j.score = score.clamp(0, 100);
    j.reason = if matched.is_empty() {
        "Few skill matches in the listing".into()
    } else {
        format!("Matches: {}", matched.iter().take(6).cloned().collect::<Vec<_>>().join(", "))
    };
    j.missing = p
        .core_skills
        .iter()
        .take(5)
        .chain(p.ai_skills.iter().take(4))
        .filter(|s| !matched.contains(s))
        .take(4)
        .cloned()
        .collect();
}

// ---------------- Groq client ----------------

struct Groq {
    http: reqwest::Client,
    key: String,
    base: String,
    /// Models with web search, tried in order (each has its own daily token limit)
    search_models: Vec<String>,
    /// Models for scoring and letters, tried in order
    text_models: Vec<String>,
    /// Models that hit their daily limit during this run – skipped from then on
    exhausted: Mutex<HashSet<String>>,
}

/// Groq reply: the text plus the web pages its search tool looked at
struct Reply {
    text: String,
    pages: Vec<(String, String, String)>, // (title, url, snippet)
}

/// Extra request fields that suit each model family
fn model_extra(model: &str, effort: &str, max_tokens: u32) -> Value {
    if model.starts_with("openai/gpt-oss") {
        json!({ "reasoning_effort": effort, "max_completion_tokens": max_tokens })
    } else if model.contains("qwen") {
        json!({ "reasoning_format": "hidden", "max_completion_tokens": max_tokens })
    } else {
        json!({ "max_completion_tokens": max_tokens })
    }
}

/// "Please try again in 1m2.5s" → seconds
fn retry_after(msg: &str) -> u64 {
    Regex::new(r"try again in (?:(\d+)m)?([\d.]+)s")
        .unwrap()
        .captures(msg)
        .map(|c| {
            let m: u64 = c.get(1).and_then(|x| x.as_str().parse().ok()).unwrap_or(0);
            let sec: f64 = c[2].parse().unwrap_or(20.0);
            m * 60 + sec.ceil() as u64
        })
        .unwrap_or(20)
}

impl Groq {
    /// Models this key can use right now (so retired models never break the agent)
    async fn available_models(&self) -> Vec<String> {
        let res = self
            .http
            .get(format!("{}/models", self.base))
            .bearer_auth(&self.key)
            .timeout(StdDuration::from_secs(30))
            .send()
            .await;
        let Ok(res) = res else { return vec![] };
        let Ok(v) = res.json::<Value>().await else { return vec![] };
        v["data"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect())
            .unwrap_or_default()
    }

    fn is_exhausted(&self, model: &str) -> bool {
        self.exhausted.lock().unwrap().contains(model)
    }

    async fn chat(&self, model: &str, messages: Value, extra: Value) -> Result<Reply> {
        if self.is_exhausted(model) {
            return Err(anyhow!("{model} daily limit used up"));
        }
        let mut body = json!({ "model": model, "temperature": 0.2, "messages": messages });
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        for attempt in 0..3 {
            let res = self
                .http
                .post(format!("{}/chat/completions", self.base))
                .bearer_auth(&self.key)
                .json(&body)
                .timeout(StdDuration::from_secs(180))
                .send()
                .await?;
            let status = res.status().as_u16();
            if status == 200 {
                let v: Value = res.json().await?;
                let msg = &v["choices"][0]["message"];
                let mut pages = vec![];
                for t in msg["executed_tools"].as_array().cloned().unwrap_or_default() {
                    for r in t["search_results"]["results"].as_array().cloned().unwrap_or_default() {
                        let url = r["url"].as_str().unwrap_or("").to_string();
                        if !url.is_empty() {
                            pages.push((
                                r["title"].as_str().unwrap_or("").to_string(),
                                url,
                                r["content"].as_str().unwrap_or("").chars().take(1500).collect(),
                            ));
                        }
                    }
                }
                return Ok(Reply { text: msg["content"].as_str().unwrap_or("").to_string(), pages });
            }
            let txt = res.text().await.unwrap_or_default();
            let short: String = txt.chars().take(160).collect();
            if status == 429 {
                let daily = txt.contains("per day");
                if daily {
                    // Daily quota is gone – waiting won't help, move to the next model
                    self.exhausted.lock().unwrap().insert(model.to_string());
                    println!("  {model}: daily limit reached – switching model");
                    return Err(anyhow!("{model} daily limit used up"));
                }
                if attempt < 2 {
                    let wait = retry_after(&txt).min(90) + 2;
                    println!("  {model}: per-minute limit – waiting {wait}s");
                    tokio::time::sleep(StdDuration::from_secs(wait)).await;
                    continue;
                }
            }
            if status == 413 {
                return Err(anyhow!("{model}: request too large for free tier"));
            }
            return Err(anyhow!("Groq {status} {short}"));
        }
        Err(anyhow!("Groq rate limited"))
    }

    /// Try each model in turn until one answers
    async fn chat_any(&self, models: &[String], messages: Value, effort: &str, max_tokens: u32) -> Result<String> {
        let mut last = anyhow!("no model available");
        for m in models {
            if self.is_exhausted(m) {
                continue;
            }
            match self.chat(m, messages.clone(), model_extra(m, effort, max_tokens)).await {
                Ok(r) if !r.text.trim().is_empty() => return Ok(r.text),
                Ok(_) => last = anyhow!("{m} gave an empty reply"),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

async fn pause() {
    tokio::time::sleep(StdDuration::from_millis(
        env("PAUSE_MS").and_then(|v| v.parse().ok()).unwrap_or(2500),
    ))
    .await;
}

// ---------------- Sources ----------------

fn looks_like_job_page(url: &str) -> bool {
    let u = url.to_lowercase();
    let job_sites = ["turing.com/jobs", "uplers.", "arc.dev", "weworkremotely.", "himalayas.app", "remoteok.", "linkedin.com/jobs", "linkedin.com/posts", "linkedin.com/feed/update", "naukri.com", "monster", "shine.com", "timesjobs.", "apna.co", "indeed.", "foundit.", "instahyre.com", "glassdoor.", "hirist.", "iimjobs.", "cutshort.", "wellfound.", "greenhouse.io", "lever.co", "workday", "smartrecruiters", "ashbyhq"];
    job_sites.iter().any(|s| u.contains(s)) || u.contains("/job") || u.contains("career")
}

/// "Tech Lead - .NET job at StarRez - Instahyre" → ("Tech Lead - .NET", "StarRez")
/// "Optum hiring Senior Engineer Job in Hyderābād" → ("Senior Engineer", "Optum")
fn tidy_title(title: &str, company: &str) -> (String, String) {
    let t = title.trim();
    if let Some(c) = Regex::new(r"^(.+?) job at (.+?) - Instahyre$").unwrap().captures(t) {
        return (c[1].to_string(), c[2].to_string());
    }
    if let Some(c) = Regex::new(r"^(.+?) hiring (.+?) Job in .+$").unwrap().captures(t) {
        return (c[2].to_string(), c[1].to_string());
    }
    // LinkedIn job pages as Google shows them:
    // "ML Engineer at EazyML — India | LinkedIn Jobs", "MLOps Engineer at Irth — India - Jobs - LinkedIn"
    // (Google often cuts the "| LinkedIn" ending off, so only the long dash before the location is required)
    if let Some(c) = Regex::new(r"^(.+) at (.+?) [—–] [^—–]+$").unwrap().captures(t) {
        if !c[2].contains(" at ") {
            return (c[1].trim().to_string(), c[2].trim().to_string());
        }
    }
    let t = Regex::new(r"\s*[|–-]\s*(LinkedIn|Naukri\.com|Naukri|Indeed|Glassdoor|Instahyre|Foundit|foundit|Shine\.com|TimesJobs|Cutshort|Jooble|SimplyHired)\s*$")
        .unwrap()
        .replace(t, "")
        .to_string();
    (t, company.to_string())
}

fn push_job(out: &mut Vec<Job>, title: &str, company: &str, location: &str, url: &str, posted: &str, salary: &str, email: &str, summary: &str) {
    let url = url.trim();
    let (title, company) = tidy_title(title, company);
    let (title, company) = (title.as_str(), company.as_str());
    if url.is_empty() || title.is_empty() || !url.starts_with("http") {
        return;
    }
    let mut email = email.trim().to_string();
    if !valid_email(&email) {
        email = find_email(summary);
    }
    out.push(Job {
        id: job_id(url),
        source: source_from_url(url),
        title: title.to_string(),
        company: if company.trim().is_empty() { "Unknown".into() } else { company.trim().to_string() },
        location: location.to_string(),
        posted: posted.to_string(),
        salary: salary.to_string(),
        recruiter_email: email,
        summary: summary.to_string(),
        url: url.to_string(),
        ..Default::default()
    });
}

/// How many days ago a job was posted, from "2026-12-08", "2026-12-08T10:00", "3 days ago",
/// "2 weeks ago", "1 month ago", "30+ days ago", "today", "just posted"… None when unknown.
fn post_age_days(posted: &str, today: NaiveDate) -> Option<i64> {
    let t = posted.trim().to_lowercase();
    if t.is_empty() {
        return None;
    }
    if t.len() >= 10 {
        if let Ok(d) = NaiveDate::parse_from_str(&t[..10], "%Y-%m-%d") {
            return Some((today - d).num_days().max(0));
        }
    }
    // "30/10/2026", "30-10-2026", "4 Dec 2026", "Dec 4, 2026", "04 December 2026"
    let cleaned = t.replace(',', " ").replace("posted on", "").replace("posted", "");
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    for f in ["%d/%m/%Y", "%d-%m-%Y", "%d %b %Y", "%d %B %Y", "%b %d %Y", "%B %d %Y"] {
        if let Ok(d) = NaiveDate::parse_from_str(&cleaned, f) {
            return Some((today - d).num_days().max(0));
        }
    }
    if let Some(m) = Regex::new(r"\b(\d{1,2})[/-](\d{1,2})[/-](\d{4})\b").unwrap().captures(&t) {
        if let Some(d) = NaiveDate::from_ymd_opt(m[3].parse().unwrap_or(0), m[2].parse().unwrap_or(0), m[1].parse().unwrap_or(0)) {
            return Some((today - d).num_days().max(0));
        }
    }
    if ["today", "just now", "just posted", "few hours", "hours ago", "hour ago", "minutes ago", "active today"]
        .iter()
        .any(|w| t.contains(w))
    {
        return Some(0);
    }
    if t.contains("yesterday") {
        return Some(1);
    }
    let re = Regex::new(r"(\d+)\s*\+?\s*(day|week|month|year)s?").unwrap();
    if let Some(c) = re.captures(&t) {
        let n: i64 = c[1].parse().unwrap_or(0);
        return Some(match &c[2] {
            "day" => n,
            "week" => n * 7,
            "month" => n * 30,
            _ => n * 365,
        });
    }
    if Regex::new(r"\b(a|one) (week|month|year) ago").unwrap().is_match(&t) {
        return Some(if t.contains("week") { 7 } else if t.contains("month") { 30 } else { 365 });
    }
    None
}

/// Find a "posted 3 days ago" style phrase inside page text
fn find_posted(text: &str) -> String {
    Regex::new(r"(?i)(\d+\+?\s*(?:day|week|month|year)s?\s+ago|just posted|today|yesterday)")
        .unwrap()
        .find(text)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

async fn groq_search(g: &Groq, query: &str, today: &str, max_age: i64) -> Result<Vec<Job>> {
    let system = "You find real, currently open job postings using web search. Search once or twice, then answer. \
Today is TODAY. Only include jobs POSTED IN THE LAST MAXAGE DAYS; skip anything older or with no sign of being recent. \
Only include jobs you actually found in the search results, with the exact URL of the job posting. Never invent jobs, links or emails. \
Results can be job pages on portals OR hiring posts by HR / recruiters (for example LinkedIn posts with #hiring). \
For remote job sites, only include roles open to candidates in India, Singapore or worldwide (skip US-only / EU-only). \
For a hiring post: title = the role being hired, company = the hiring company, url = the post's URL, contact_email = the email written in the post. \
Your final answer must be ONLY this JSON, with no other text: {\"jobs\":[{\"title\":\"\",\"company\":\"\",\"location\":\"\",\"url\":\"\",\"posted\":\"posting date as YYYY-MM-DD, or the page's text like 3 days ago\",\
\"salary\":\"if shown, else empty\",\"contact_email\":\"recruiter email only if it is written in the posting, else empty\",\
\"summary\":\"required skills, tech stack, years of experience and domain (max 40 words)\"}]}"
        .replace("TODAY", today)
        .replace("MAXAGE", &max_age.to_string());
    let user = format!("Search the web and list up to 10 job postings from the last {max_age} days for: {query}");
    let messages = json!([{"role":"system","content":system},{"role":"user","content":user}]);

    let mut last = anyhow!("no search model available");
    for model in &g.search_models {
        if g.is_exhausted(model) {
            continue;
        }
        let extra = if model.starts_with("openai/gpt-oss") {
            json!({ "tools": [{ "type": "browser_search" }], "tool_choice": "required", "reasoning_effort": "low", "max_completion_tokens": 3000 })
        } else {
            json!({ "max_completion_tokens": 3000 })
        };
        let reply = match g.chat(model, messages.clone(), extra).await {
            Ok(r) => r,
            Err(e) => {
                last = e;
                continue;
            }
        };
        let mut out = vec![];
        if let Some(v) = parse_json_loose(&reply.text) {
            for j in v["jobs"].as_array().cloned().unwrap_or_default() {
                let s = |k: &str| j[k].as_str().unwrap_or("").to_string();
                push_job(&mut out, &s("title"), &s("company"), &s("location"), &s("url"), &s("posted"), &s("salary"), &s("contact_email"), &s("summary"));
            }
        }
        // Model answered in plain text? Use the job pages its web search actually opened.
        if out.is_empty() {
            for (title, url, snippet) in &reply.pages {
                if looks_like_job_page(url) {
                    let title = title.split(" | ").next().unwrap_or(title);
                    push_job(&mut out, title, "", "", url, &find_posted(snippet), "", "", snippet);
                }
            }
            if !out.is_empty() {
                println!("    (used {} pages from the search results)", out.len());
            }
        }
        if out.is_empty() && reply.pages.is_empty() && parse_json_loose(&reply.text).is_none() {
            let preview: String = reply.text.chars().take(150).collect();
            last = anyhow!("no JSON in reply from {model}: {preview}");
            continue;
        }
        println!("    via {model}");
        return Ok(out);
    }
    Err(last)
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn xml_tag(block: &str, tag: &str) -> String {
    let re = Regex::new(&format!(r"(?s)<{tag}[^>]*>(.*?)</{tag}>")).unwrap();
    re.captures(block)
        .map(|c| c[1].replace("<![CDATA[", "").replace("]]>", ""))
        .unwrap_or_default()
}

/// Search-result pages ("Python Jobs – 135 Open Jobs Today", ".../search?q=...") are lists, not one job
fn is_listing_page(title: &str, url: &str) -> bool {
    let u = url.to_lowercase();
    ["/search?", "/search/", "/jobs?q=", "/jobs/search", "/q-"].iter().any(|k| u.contains(k))
        || Regex::new(r"(?i)\b\d[\d,]*\+?\s+(open\s+)?(jobs|vacancies|openings)\b|^.{0,60}\bjobs in\b").unwrap().is_match(title)
}

/// RSS / Atom feeds (Google Alerts → "Deliver to: RSS feed", or any job RSS). Free, uses no AI tokens.
async fn alert_feeds(http: &reqwest::Client, p: &Profile) -> Vec<Job> {
    let mut out = vec![];
    let item_re = Regex::new(r"(?s)<(item|entry)\b.*?</(item|entry)>").unwrap();
    let href_re = Regex::new(r#"<link[^>]*href="([^"]+)""#).unwrap();
    for feed in &p.alert_feeds {
        let Ok(res) = http.get(feed).timeout(StdDuration::from_secs(30)).send().await else { continue };
        let Ok(xml) = res.text().await else { continue };
        let mut n = 0;
        for m in item_re.find_iter(&xml) {
            let block = m.as_str();
            let title = strip_html(&strip_html(&xml_tag(block, "title")));
            let mut link = strip_html(&xml_tag(block, "link"));
            if link.is_empty() {
                link = href_re.captures(block).map(|c| c[1].replace("&amp;", "&")).unwrap_or_default();
            }
            // Google Alerts wraps links: https://www.google.com/url?...&url=REAL&...
            if link.contains("google.com/url") {
                if let Some(u) = link.split(['?', '&']).find_map(|kv| kv.strip_prefix("url=")) {
                    link = pct_decode(u);
                }
            }
            let summary = strip_html(&strip_html(&{
                let c = xml_tag(block, "description");
                if c.is_empty() { xml_tag(block, "content") } else { c }
            }));
            let date_txt = [xml_tag(block, "pubDate"), xml_tag(block, "published"), xml_tag(block, "updated")]
                .into_iter()
                .find(|d| !d.trim().is_empty())
                .unwrap_or_default();
            let posted = chrono::DateTime::parse_from_rfc2822(date_txt.trim())
                .or_else(|_| chrono::DateTime::parse_from_rfc3339(date_txt.trim()))
                .map(|d| d.with_timezone(&Kolkata).format("%Y-%m-%d").to_string())
                .unwrap_or_default();
            if is_listing_page(&title, &link) {
                continue;
            }
            let before = out.len();
            push_job(&mut out, &title, "", "", &link, &posted, "", "", &summary);
            if out.len() > before {
                let j = out.last_mut().unwrap();
                if j.source == "Company site" {
                    j.source = "Google Alert".into();
                }
                n += 1;
            }
        }
        println!("  feed → {n} items");
    }
    out
}

/// "https://novartis.wd3.myworkdayjobs.com/en-US/Novartis_Careers/..." → (base URL, tenant, site)
fn workday_parts(url: &str) -> Option<(String, String, String)> {
    let re = Regex::new(r"(?i)^(https://([a-z0-9-]+)\.wd\d+\.myworkdayjobs\.com)/(?:[a-z]{2}-[a-z]{2}/)?([^/?#]+)").unwrap();
    let c = re.captures(url.trim())?;
    Some((c[1].to_lowercase(), c[2].to_lowercase(), c[3].to_string()))
}

/// Collect (facet parameter, value id, value name) from Workday's facet tree
fn workday_facet_values(facets: &Value, out: &mut Vec<(String, String, String)>) {
    for f in facets.as_array().cloned().unwrap_or_default() {
        let param = f["facetParameter"].as_str().unwrap_or("").to_string();
        for v in f["values"].as_array().cloned().unwrap_or_default() {
            if v["values"].is_array() {
                // Group (e.g. "Locations") holding the real facet one level down
                workday_facet_values(&json!([v]), out);
            } else if let (Some(id), Some(name)) = (v["id"].as_str(), v["descriptor"].as_str()) {
                out.push((param.clone(), id.to_string(), name.to_string()));
            }
        }
    }
}

/// The location filter for your places: a country facet if the site has one ("Country": India),
/// otherwise its location list ("locations": "India - Chennai", "Bengaluru"…). None when nothing matches.
fn workday_location_filter(facets: &Value, places: &[String]) -> Option<Value> {
    let mut vals = vec![];
    workday_facet_values(facets, &mut vals);
    let mut by_param: Vec<(String, Vec<String>)> = vec![];
    for (param, id, name) in vals {
        let p = param.to_lowercase();
        if !(p.contains("country") || p.contains("location")) {
            continue;
        }
        let n = name.to_lowercase();
        if !places.iter().any(|pl| has_word(&n, pl)) {
            continue;
        }
        match by_param.iter_mut().find(|(k, _)| *k == param) {
            Some((_, ids)) => ids.push(id),
            None => by_param.push((param, vec![id])),
        }
    }
    let pick = by_param
        .iter()
        .find(|(k, _)| k.to_lowercase().contains("country"))
        .or_else(|| by_param.iter().max_by_key(|(_, ids)| ids.len()))?;
    Some(json!({ pick.0.clone(): pick.1 }))
}

/// Company career sites on Workday, through the public JSON API their careers pages use.
/// Lists matching jobs, keeps those in your locations and age window, then opens each new one for its description.
async fn workday(http: &reqwest::Client, p: &Profile, known: &HashSet<String>) -> Vec<Job> {
    let mut out = vec![];
    let multi_loc = Regex::new(r"^\d+ locations?$").unwrap();
    let today = Utc::now().with_timezone(&Kolkata).date_naive();
    // Whole words ("IN-INDIANAPOLIS" is not India); "Remote" only counts with an allowed region ("US, CA, Remote" doesn't)
    let loc_ok = |text: &str, extra: &[String]| {
        let t = text.to_lowercase();
        let place = p.good_locations.iter().chain(extra.iter()).filter(|l| l.as_str() != "remote").any(|l| has_word(&t, &l.to_lowercase()));
        let remote = has_word(&t, "remote") && p.remote_allowed_locations.iter().any(|l| has_word(&t, l));
        place || remote
    };
    for ws in &p.workday_sites {
        let Some((base, tenant, site)) = workday_parts(&ws.url) else {
            println!("  Workday: can't read {} (expected https://NAME.wdN.myworkdayjobs.com/SITE)", ws.url);
            continue;
        };
        let company = if ws.company.trim().is_empty() {
            let mut c = tenant.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        } else {
            ws.company.trim().to_string()
        };
        let api = format!("{base}/wday/cxs/{tenant}/{site}");
        let req = |b: reqwest::RequestBuilder| {
            b.header("Accept", "application/json")
                .header("Origin", base.as_str())
                .header("Referer", format!("{base}/{site}"))
                .timeout(StdDuration::from_secs(30))
        };
        // Big employers list thousands of jobs worldwide: filter to your countries/cities first,
        // so India and Singapore roles aren't pushed out of the top 20 by US and Europe
        let places: Vec<String> = p
            .good_locations
            .iter()
            .chain(ws.locations.iter())
            .filter(|l| l.as_str() != "remote")
            .map(|l| l.to_lowercase())
            .collect();
        let probe = json!({ "appliedFacets": {}, "limit": 1, "offset": 0, "searchText": "" });
        let facets: Value = match req(http.post(format!("{api}/jobs")).json(&probe)).send().await {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.map(|v| v["facets"].clone()).unwrap_or_default(),
            _ => Value::Null,
        };
        tokio::time::sleep(StdDuration::from_millis(800)).await;
        let filter = workday_location_filter(&facets, &places).unwrap_or_else(|| json!({}));
        if filter.as_object().is_some_and(|o| !o.is_empty()) {
            let (k, v) = filter.as_object().unwrap().iter().next().unwrap();
            println!("  Workday {company}: filtering by {k} ({} values)", v.as_array().map_or(0, |a| a.len()));
        }
        // (path, title, location text, posted text) – one entry per posting across all keywords
        let mut hits: Vec<(String, String, String, String)> = vec![];
        let mut seen: HashSet<String> = HashSet::new();
        for q in &p.workday_searches {
            let body = json!({ "appliedFacets": filter, "limit": 20, "offset": 0, "searchText": q });
            let res = req(http.post(format!("{api}/jobs")).json(&body)).send().await;
            tokio::time::sleep(StdDuration::from_millis(800)).await;
            let v: Value = match res {
                Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
                Ok(r) => {
                    println!("  Workday {company} \"{q}\": HTTP {}", r.status().as_u16());
                    continue;
                }
                Err(e) => {
                    println!("  Workday {company} \"{q}\": {e}");
                    continue;
                }
            };
            for j in v["jobPostings"].as_array().cloned().unwrap_or_default() {
                let s = |k: &str| j[k].as_str().unwrap_or("").to_string();
                let path = s("externalPath");
                if path.is_empty() || !seen.insert(path.clone()) {
                    continue;
                }
                let (loc, posted) = (s("locationsText"), s("postedOn"));
                // "2 Locations" hides the cities: check those on the detail page
                if !loc_ok(&loc, &ws.locations) && !multi_loc.is_match(&loc.to_lowercase()) {
                    continue;
                }
                if post_age_days(&posted, today).is_some_and(|a| a > p.max_post_age_days) {
                    continue;
                }
                hits.push((path, s("title"), loc, posted));
            }
        }
        let mut n = 0;
        let mut details = 0;
        for (path, title, loc, posted) in hits {
            let url = format!("{base}/{site}{path}");
            if known.contains(&job_id(&url)) {
                continue; // already on the dashboard, no need to open it again
            }
            if details >= p.workday_max_details_per_site {
                break;
            }
            details += 1;
            let res = req(http.get(format!("{api}{path}"))).send().await;
            tokio::time::sleep(StdDuration::from_millis(800)).await;
            let Ok(res) = res else { continue };
            let Ok(v) = res.json::<Value>().await else { continue };
            let info = &v["jobPostingInfo"];
            let mut locs = vec![info["location"].as_str().unwrap_or(&loc).to_string()];
            for l in info["additionalLocations"].as_array().cloned().unwrap_or_default() {
                if let Some(l) = l.as_str() {
                    locs.push(l.to_string());
                }
            }
            let location = locs.join(" · ");
            if !loc_ok(&location, &ws.locations) {
                continue;
            }
            let posted = info["startDate"].as_str().filter(|d| d.len() >= 10).map(String::from).unwrap_or(posted);
            let text = strip_html(info["jobDescription"].as_str().unwrap_or(""));
            let summary: String = text.chars().take(1500).collect();
            let url = info["externalUrl"].as_str().filter(|u| u.starts_with("http")).map(String::from).unwrap_or(url);
            // No recruiter email here: Workday descriptions only carry generic HR / accommodation addresses
            push_job(&mut out, info["title"].as_str().unwrap_or(&title), &company, &location, &url, &posted, "", "", &summary);
            if let Some(j) = out.last_mut() {
                j.source = "Workday".into();
                j.skill_match = workday_skill_match(p, &j.title, &text);
                j.recruiter_email.clear();
            }
            n += 1;
        }
        println!("  Workday {company}: {n} new jobs in your locations");
    }
    out
}

/// Source name for jobs read from BCG's careers site
const BCG: &str = "BCG";
/// A BCG job leaves the dashboard once it has been missing from the sitemap for more than this many days
const BCG_GRACE_DAYS: i64 = 3;

fn sitemap_locs(xml: &str) -> Vec<String> {
    Regex::new(r"<loc>\s*([^<]+?)\s*</loc>")
        .unwrap()
        .captures_iter(xml)
        .map(|c| c[1].replace("&amp;", "&"))
        .collect()
}

/// ".../job/52234/AI-Tech-Consultant-Amsterdam-BCG-Platinion" → "AI Tech Consultant Amsterdam BCG Platinion"
fn bcg_slug_title(url: &str) -> Option<String> {
    let c = Regex::new(r"/job/\d+/([^/?#]+)").unwrap().captures(url)?;
    let words = pct_decode(&c[1]).replace('-', " ");
    Some(words.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn bcg_wanted(url: &str, cfg: &BcgConfig) -> bool {
    let Some(title) = bcg_slug_title(url) else { return false };
    let t = title.to_lowercase();
    let any = |words: &[String]| words.iter().any(|w| has_word(&t, &w.to_lowercase()));
    any(&cfg.places) && any(&cfg.titles) && !any(&cfg.skip_titles)
}

/// "AI Tech Consultant - Amsterdam | BCG Platinion" → ("AI Tech Consultant - Amsterdam", "BCG Platinion")
fn bcg_company(title: &str) -> (String, String) {
    match Regex::new(r"(?i)^(.+?)\s*[|–-]?\s*\b(BCG Platinion|BCG X)$").unwrap().captures(title.trim()) {
        Some(c) => (c[1].trim().to_string(), c[2].to_string()),
        None => (title.trim().to_string(), "BCG".into()),
    }
}

/// Find `"description"` in schema.org JobPosting data, wherever it sits in the JSON
fn job_posting_description(v: &Value) -> Option<String> {
    match v {
        Value::Array(a) => a.iter().find_map(job_posting_description),
        Value::Object(o) if v["@type"] == "JobPosting" => o.get("description")?.as_str().map(String::from),
        Value::Object(o) => o.values().find_map(job_posting_description),
        _ => None,
    }
}

/// The job text from a BCG job page: schema.org data if the page has it, else the page's own embedded
/// data (`phApp.ddo = {...}`). None when neither is there.
fn bcg_description(html: &str) -> Option<String> {
    let ld = Regex::new(r#"(?s)<script[^>]*application/ld\+json[^>]*>(.*?)</script>"#).unwrap();
    let from_ld = ld
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<Value>(c[1].trim()).ok())
        .find_map(|v| job_posting_description(&v));
    let from_page = || {
        let start = html.find("phApp.ddo")?;
        let json = &html[start + html[start..].find('{')?..];
        // Reads one JSON value and ignores the script that follows it
        let v = serde_json::Deserializer::from_str(json).into_iter::<Value>().next()?.ok()?;
        v["jobDetail"]["data"]["job"]["description"].as_str().map(String::from)
    };
    from_ld.or_else(from_page).map(|d| strip_html(&d)).filter(|d| !d.is_empty())
}

/// The part that matters for scoring: skip "Who We Are" and start at "What You'll Do"
fn bcg_summary(text: &str) -> String {
    let start = Regex::new(r"(?i)what you.{1,8}ll do").unwrap().find(text).map_or(0, |m| m.start());
    text[start..].chars().take(1500).collect()
}

/// Exact title and place from the page's description tag:
/// "Apply for AI Tech Consultant - Amsterdam | BCG Platinion job with BCG in Amsterdam, Netherlands. Technology and Engineering at BCG"
fn bcg_title_place(html: &str) -> Option<(String, String)> {
    let c = Regex::new(r"Apply for ([^<>\x22]+?) job with BCG in ([^<>\x22]+?)(?:\.\s+[^.<>\x22]* at BCG)?\.?\s*\x22").unwrap().captures(html)?;
    Some((strip_html(&c[1]), strip_html(&c[2])))
}

async fn get_page(http: &reqwest::Client, url: &str) -> Result<String> {
    let res = http.get(url).timeout(StdDuration::from_secs(30)).send().await?.error_for_status()?;
    Ok(res.text().await?)
}

/// BCG careers site. Every matching job still in the sitemap is returned, so known ones stay marked as open;
/// only new ones have their page opened. The page can claim a job "has been filled" while it's still open
/// (that text is a placeholder until its script runs), so being in the sitemap is what counts as open.
/// The flag is false when the sitemap couldn't be read in full: a missing job may then still be open.
async fn bcg(http: &reqwest::Client, cfg: &BcgConfig, known: &HashSet<String>) -> (Vec<Job>, bool) {
    let index = match get_page(http, &cfg.sitemap).await {
        Ok(x) => x,
        Err(e) => {
            println!("  BCG: sitemap failed: {e}");
            return (vec![], false);
        }
    };
    // The index points to more sitemaps; a plain sitemap holds the jobs itself
    let mut complete = true;
    let mut locs = vec![];
    if index.contains("<sitemapindex") {
        for sm in sitemap_locs(&index) {
            match get_page(http, &sm).await {
                Ok(x) => locs.extend(sitemap_locs(&x)),
                Err(e) => {
                    println!("  BCG: {sm} failed: {e}");
                    complete = false;
                }
            }
            tokio::time::sleep(StdDuration::from_millis(800)).await;
        }
    } else {
        locs = sitemap_locs(&index);
    }
    let total = locs.iter().filter(|u| u.contains("/job/")).count();
    let mut seen = HashSet::new();
    let wanted: Vec<String> = locs.into_iter().filter(|u| bcg_wanted(u, cfg) && seen.insert(u.clone())).collect();
    let (mut out, mut opened, mut full, mut later) = (vec![], 0, 0, 0);
    for url in &wanted {
        let slug = bcg_slug_title(url).unwrap_or_default();
        let is_known = known.contains(&job_id(url));
        let (mut title, mut place, mut summary) = (slug, String::new(), String::new());
        if !is_known {
            if opened >= cfg.max_details {
                later += 1;
                continue;
            }
            opened += 1;
            match get_page(http, url).await {
                Ok(html) => {
                    if let Some((t, p)) = bcg_title_place(&html) {
                        (title, place) = (t, p);
                    }
                    if let Some(d) = bcg_description(&html) {
                        full += 1;
                        summary = bcg_summary(&d);
                    }
                }
                Err(e) => println!("  BCG: {url} failed: {e}"),
            }
            tokio::time::sleep(StdDuration::from_millis(800)).await;
        }
        let (title, company) = bcg_company(&title);
        // No posting date: BCG roles stay open for months and the dashboard hides old dates
        let before = out.len();
        push_job(&mut out, &title, &company, &place, url, "", "", "", &summary);
        if out.len() > before {
            let j = out.last_mut().unwrap();
            j.source = BCG.into();
            j.recruiter_email.clear();
        }
    }
    println!("  BCG: {} of {total} open jobs match, {opened} new ({full} with full text, {later} left for next run)", wanted.len());
    (out, complete && total > 0)
}

fn names_skill(p: &Profile, text: &str) -> bool {
    let text = text.to_lowercase();
    p.core_skills.iter().chain(p.ai_skills.iter()).any(|s| has_word(&text, s))
}

/// Workday descriptions often open with a long company introduction, so check all of the text, and accept
/// AI or ML in the title. One skill somewhere in a long text says little ("GCP" is also Good Clinical Practice,
/// and company blurbs mention machine learning), so it takes at least 3 different ones.
fn workday_skill_match(p: &Profile, title: &str, description: &str) -> bool {
    let t = title.to_lowercase();
    let d = description.to_lowercase();
    has_word(&t, "ai")
        || has_word(&t, "ml")
        || p.core_skills.iter().chain(p.ai_skills.iter()).filter(|s| has_word(&d, s)).count() >= 3
}

/// Does the job mention at least one of your skills? BCG jobs were already chosen by title.
fn skill_ok(p: &Profile, j: &Job) -> bool {
    !p.require_skill_match || j.source == BCG || j.skill_match || names_skill(p, &format!("{} {}", j.title, j.summary))
}

/// Should a saved job stay on the dashboard? `bcg_read` is false when BCG's sitemap couldn't be read this run:
/// its jobs then all stay, however long the outage lasts.
fn keep_job(p: &Profile, j: &Job, today: NaiveDate, bcg_read: bool) -> bool {
    let day = |days: i64| (today - Duration::days(days)).format("%Y-%m-%d").to_string();
    if j.source == BCG {
        return !bcg_read || j.last_seen >= day(BCG_GRACE_DAYS);
    }
    (j.first_seen.is_empty() || j.first_seen >= day(p.keep_days))
        && post_age_days(&j.posted, today).map_or(true, |a| a <= p.max_post_age_days)
        && skill_ok(p, j)
}

async fn remotive(http: &reqwest::Client, p: &Profile) -> Vec<Job> {
    let base = env("REMOTIVE_URL").unwrap_or_else(|| "https://remotive.com/api/remote-jobs".into());
    let mut out = vec![];
    for q in &p.remotive_searches {
        let res = http
            .get(&base)
            .query(&[("search", q.as_str()), ("limit", "50")])
            .timeout(StdDuration::from_secs(30))
            .send()
            .await;
        let Ok(res) = res else { continue };
        let Ok(v) = res.json::<Value>().await else { continue };
        for j in v["jobs"].as_array().cloned().unwrap_or_default() {
            let loc = j["candidate_required_location"].as_str().unwrap_or("").to_lowercase();
            if !p.remote_allowed_locations.iter().any(|l| loc.contains(l.as_str())) {
                continue;
            }
            let url = j["url"].as_str().unwrap_or("").to_string();
            let desc = strip_html(j["description"].as_str().unwrap_or(""));
            out.push(Job {
                id: job_id(&url),
                source: "Remotive".into(),
                title: j["title"].as_str().unwrap_or("").to_string(),
                company: j["company_name"].as_str().unwrap_or("").to_string(),
                location: format!("Remote ({})", j["candidate_required_location"].as_str().unwrap_or("")),
                posted: j["publication_date"].as_str().unwrap_or("").chars().take(10).collect(),
                salary: j["salary"].as_str().unwrap_or("").to_string(),
                recruiter_email: find_email(&desc),
                summary: desc.chars().take(1500).collect(),
                url,
                ..Default::default()
            });
        }
    }
    out
}

/// Drop links that are clearly dead (404/410, or the site doesn't exist). Bot-blocked pages (403/999) are kept.
async fn link_alive(http: &reqwest::Client, url: &str) -> bool {
    match http.get(url).timeout(StdDuration::from_secs(10)).send().await {
        Ok(r) => !matches!(r.status().as_u16(), 404 | 410),
        Err(e) => e.is_timeout(),
    }
}

async fn ai_score(g: &Groq, p: &Profile, j: &mut Job) {
    let prompt = format!(
        "You are a recruiter. Score how well this job fits the candidate (0-100).\nCandidate: {}\nJob title: {}\nCompany: {}\nLocation: {}\nDetails: {}\n\
Reply ONLY with JSON: {{\"score\": number, \"reason\": \"one short sentence\", \"missing\": [\"skill\", \"skill\"]}}",
        p.summary, j.title, j.company, j.location, j.summary.chars().take(1500).collect::<String>()
    );
    match g.chat_any(&g.text_models, json!([{"role":"user","content":prompt}]), "low", 1500).await {
        Ok(reply) => {
            if let Some(v) = parse_json_loose(&reply) {
                if let Some(s) = v["score"].as_f64() {
                    j.score = (s.round() as i64).clamp(0, 100);
                    j.reason = v["reason"].as_str().unwrap_or("").to_string();
                    j.missing = v["missing"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).take(4).collect())
                        .unwrap_or_default();
                    j.ai = true;
                }
            }
        }
        Err(e) => println!("  AI score failed: {e}"),
    }
}

async fn cover_letter(g: &Groq, p: &Profile, j: &mut Job) {
    let contact = if p.phone.trim().is_empty() { p.email.clone() } else { format!("{}, {}", p.phone, p.email) };
    let sign_off = if p.phone.trim().is_empty() { "name and email (no phone number)" } else { "name, phone and email" };
    let prompt = format!(
        "Write a short job application email for this candidate. Use only facts from the candidate profile; do not invent experience.\n\
Candidate: {name}, {contact}\nProfile: {summary}\n\nJob: {title} at {company} ({location})\nJob details: {details}\n\n\
Rules: 120-170 words, warm and professional, mention 2-3 skills that match the job, end with the candidate's {sign_off}.\n\
Reply ONLY with JSON: {{\"subject\": \"email subject line\", \"letter\": \"the email body\"}}",
        name = p.name,
        summary = p.summary,
        title = j.title,
        company = j.company,
        location = j.location,
        details = j.summary.chars().take(1200).collect::<String>()
    );
    match g.chat_any(&g.text_models, json!([{"role":"user","content":prompt}]), "low", 2000).await {
        Ok(reply) => {
            if let Some(v) = parse_json_loose(&reply) {
                let letter = v["letter"].as_str().unwrap_or("").trim().to_string();
                if !letter.is_empty() {
                    j.cover_subject = v["subject"].as_str().unwrap_or("").to_string();
                    j.cover_letter = letter;
                }
            }
        }
        Err(e) => println!("  Cover letter failed: {e}"),
    }
}

// ---------------- Main ----------------

fn next_runs_ist() -> Vec<String> {
    vec!["10:00 AM".into(), "1:00 PM".into(), "4:00 PM".into(), "8:00 PM".into()]
}

/// Which quarter of the search list to use (same windows as the workflow):
/// before 1 PM → 0, 1–3:59 PM → 1, 4–7:59 PM → 2, 8 PM onwards → 3
fn current_slot() -> usize {
    if let Some(s) = env("SLOT").and_then(|v| v.parse::<usize>().ok()) {
        return s.min(3);
    }
    let h = Utc::now().with_timezone(&Kolkata).hour();
    match h {
        0..=12 => 0,
        13..=15 => 1,
        16..=19 => 2,
        _ => 3,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let profile_path = env("PROFILE_PATH").unwrap_or_else(|| "profile.json".into());
    let out_path = env("OUT_PATH").unwrap_or_else(|| "site/jobs.json".into());
    let p: Profile = serde_json::from_str(&std::fs::read_to_string(&profile_path)?)?;
    let http = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (job-agent; personal job search)")
        .build()?;

    let now = Utc::now().with_timezone(&Kolkata);
    let today = now.format("%Y-%m-%d").to_string();

    // 1. Previous data from the live site (so history and statuses carry over between runs)
    let mut db: Db = Db::default();
    if let Some(pages) = env("PAGES_URL") {
        let url = format!("{}/jobs.json", pages.trim_end_matches('/'));
        match http.get(&url).timeout(StdDuration::from_secs(20)).send().await {
            Ok(r) if r.status().is_success() => {
                db = r.json().await.unwrap_or_default();
                println!("Loaded previous data: {} jobs", db.jobs.len());
            }
            _ => println!("No previous data yet (first run)"),
        }
    }

    // 2. Find jobs
    let key = env("GROQ_API_KEY").or_else(|| env("LLM_API_KEY"));
    let mut groq = key.map(|key| Groq {
        http: http.clone(),
        key,
        base: env("GROQ_BASE").unwrap_or_else(|| "https://api.groq.com/openai/v1".into()),
        search_models: vec![],
        text_models: vec![],
        exhausted: Mutex::new(HashSet::new()),
    });
    if let Some(g) = groq.as_mut() {
        let models = g.available_models().await;
        println!("Groq models available to your key: {}", models.join(", "));
        let has = |m: &str| models.is_empty() || models.iter().any(|x| x == m);
        // Web search: both gpt-oss models have browser_search and separate daily limits
        g.search_models = match env("SEARCH_MODEL") {
            Some(m) => vec![m],
            None => ["openai/gpt-oss-120b", "openai/gpt-oss-20b", "groq/compound", "groq/compound-mini"]
                .iter()
                .filter(|m| has(m))
                .map(|m| m.to_string())
                .collect(),
        };
        // Scoring and letters: use other models first so the search models keep their tokens
        let mut text: Vec<String> = vec![];
        if let Some(m) = env("SCORE_MODEL") {
            text.push(m);
        }
        let mut qwen: Vec<String> = models.iter().filter(|m| m.starts_with("qwen/qwen3")).cloned().collect();
        qwen.sort();
        qwen.reverse();
        text.extend(qwen);
        for m in ["meta-llama/llama-4-scout-17b-16e-instruct", "openai/gpt-oss-20b", "openai/gpt-oss-120b"] {
            if models.iter().any(|x| x == m) {
                text.push(m.to_string());
            }
        }
        if text.is_empty() {
            text.push("openai/gpt-oss-20b".into());
        }
        text.dedup();
        g.text_models = text;
        println!("Search models: {}", g.search_models.join(" → "));
        println!("Scoring/letter models: {}", g.text_models.join(" → "));
    }

    let mut found: Vec<Job> = vec![];
    if let Some(g) = groq.as_ref().filter(|_| !p.searches.is_empty()) {
        // Rotate through the search list: a few searches per run keeps inside the free daily tokens
        let slot = current_slot();
        let per_run = p.searches_per_run.max(1).min(p.searches.len().max(1));
        let run_no = now.ordinal() as usize * 4 + slot;
        // Every run includes LinkedIn searches (jobs + HR posts) and other portals, each list taking turns
        let is_li = |q: &&String| q.to_lowercase().contains("linkedin");
        let is_remote = |q: &&String| !q.to_lowercase().contains("linkedin") && q.to_lowercase().contains("remote");
        let li: Vec<&String> = p.searches.iter().filter(is_li).collect();
        let remote: Vec<&String> = p.searches.iter().filter(is_remote).collect();
        let other: Vec<&String> = p.searches.iter().filter(|q| !is_li(q) && !is_remote(q)).collect();
        let mut queries: Vec<&String> = vec![];
        let li_n = if other.is_empty() { per_run } else if li.is_empty() { 0 } else { (per_run + 1) / 2 };
        for i in 0..li_n.min(li.len().max(1)) {
            if !li.is_empty() {
                queries.push(li[(run_no * li_n + i) % li.len()]);
            }
        }
        let other_n = per_run - queries.len();
        for i in 0..other_n {
            if !other.is_empty() {
                queries.push(other[(run_no * other_n.max(1) + i) % other.len()]);
            }
        }
        // Remote job sites: one extra search a day, in the 8 PM run
        if slot == 3 && !remote.is_empty() {
            queries.push(remote[now.ordinal() as usize % remote.len()]);
        }
        println!("Slot {slot}: {} web searches", queries.len());
        for q in queries {
            match groq_search(g, q, &today, p.max_post_age_days).await {
                Ok(jobs) => {
                    println!("  \"{q}\" → {} jobs", jobs.len());
                    found.extend(jobs);
                }
                Err(e) => println!("  \"{q}\" failed: {e}"),
            }
            pause().await;
        }
    } else {
        println!("GROQ_API_KEY missing – web search skipped");
    }
    let rem = remotive(&http, &p).await;
    println!("Remotive: {} jobs", rem.len());
    found.extend(rem);
    if !p.workday_sites.is_empty() {
        let known: HashSet<String> = db.jobs.iter().map(|j| j.id.clone()).collect();
        let wd = workday(&http, &p, &known).await;
        println!("Workday career sites: {} jobs", wd.len());
        found.extend(wd);
    }
    let mut bcg_read = true;
    if let Some(cfg) = &p.bcg {
        let known: HashSet<String> = db.jobs.iter().filter(|j| j.source == BCG).map(|j| j.id.clone()).collect();
        let (b, read) = bcg(&http, cfg, &known).await;
        bcg_read = read;
        println!("BCG careers site: {} jobs", b.len());
        found.extend(b);
    }
    if !p.alert_feeds.is_empty() {
        let fe = alert_feeds(&http, &p).await;
        println!("Alert feeds: {} items", fe.len());
        found.extend(fe);
    }

    // Keep only recent postings. Relative dates ("3 days ago") become real dates for the dashboard.
    let today_d = now.date_naive();
    // Drop jobs that mention none of your skills (e.g. building architects, sales, writers)
    if p.require_skill_match {
        let before = found.len();
        found.retain(|j| skill_ok(&p, j));
        println!("Match at least one of your skills: {} of {}", found.len(), before);
    }
    let before = found.len();
    found.retain_mut(|j| match post_age_days(&j.posted, today_d) {
        Some(age) if age > p.max_post_age_days => false,
        Some(age) => {
            j.posted = (today_d - Duration::days(age)).format("%Y-%m-%d").to_string();
            true
        }
        None => true,
    });
    println!("Posted in the last {} days: {} of {} (older ones dropped)", p.max_post_age_days, found.len(), before);

    // 3. New vs already known (by link, then by title + company)
    let known_ids: HashMap<String, usize> = db.jobs.iter().enumerate().map(|(i, j)| (j.id.clone(), i)).collect();
    let known_keys: HashMap<String, usize> = db
        .jobs
        .iter()
        .enumerate()
        .map(|(i, j)| (format!("{}|{}", j.title.to_lowercase(), j.company.to_lowercase()), i))
        .collect();
    let mut fresh: Vec<Job> = vec![];
    let mut seen_now: HashMap<String, ()> = HashMap::new();
    let found_count = found.len();
    for j in found {
        let k = format!("{}|{}", j.title.to_lowercase(), j.company.to_lowercase());
        if seen_now.contains_key(&j.id) || seen_now.contains_key(&k) {
            continue;
        }
        seen_now.insert(j.id.clone(), ());
        seen_now.insert(k.clone(), ());
        if let Some(&i) = known_ids.get(&j.id).or_else(|| known_keys.get(&k)) {
            db.jobs[i].last_seen = today.clone();
            // First found by web search, now confirmed on BCG's own site: keep it for as long as it's listed
            if j.source == BCG {
                db.jobs[i].source = j.source;
            }
        } else {
            fresh.push(j);
        }
    }

    // 4. Remove dead links among new jobs
    let checks = futures_join(fresh.iter().map(|j| link_alive(&http, &j.url)).collect()).await;
    let mut fresh: Vec<Job> = fresh.into_iter().zip(checks).filter(|(_, ok)| *ok).map(|(j, _)| j).collect();
    println!("New jobs with working links: {}", fresh.len());

    // 5. Score new jobs
    for j in fresh.iter_mut() {
        keyword_score(&p, j);
        // BCG jobs passed your title and place filters: show them even when the AI score is unavailable
        if j.source == BCG && j.score < p.dashboard_min_score {
            j.score = p.dashboard_min_score;
            j.reason = "Matches your BCG title and place filters; not scored by AI yet".into();
        }
        j.first_seen = today.clone();
        j.last_seen = today.clone();
    }
    fresh.sort_by(|a, b| b.score.cmp(&a.score));
    if let Some(g) = &groq {
        for j in fresh.iter_mut().take(p.max_ai_scores_per_run) {
            ai_score(g, &p, j).await;
            pause().await;
        }
        fresh.sort_by(|a, b| b.score.cmp(&a.score));
        // 6. Cover letters for the best new jobs
        let mut letters = 0;
        for j in fresh.iter_mut() {
            if letters >= p.max_cover_letters_per_run || j.score < p.min_score_for_cover_letter {
                break;
            }
            cover_letter(g, &p, j).await;
            if !j.cover_letter.is_empty() {
                letters += 1;
            }
            pause().await;
        }
        println!("Cover letters written: {letters}");
    }

    // 7. Merge, drop old jobs, save
    let new_count = fresh.len();
    db.jobs.extend(fresh);
    let max_age = p.max_post_age_days;
    db.jobs.retain(|j| keep_job(&p, j, today_d, bcg_read));
    // Tidy titles and dates of jobs saved by earlier versions
    for j in db.jobs.iter_mut() {
        let (t, c) = tidy_title(&j.title, &j.company);
        j.title = t;
        if !c.is_empty() {
            j.company = c;
        }
        if let Some(age) = post_age_days(&j.posted, today_d) {
            j.posted = (today_d - Duration::days(age)).format("%Y-%m-%d").to_string();
        }
    }
    // Cover letters are public on the dashboard: with no phone in profile.json, make sure none appears in any letter
    if p.phone.trim().is_empty() {
        let mut cleaned = 0;
        for j in db.jobs.iter_mut() {
            let c = scrub_phone(&j.cover_letter);
            if c != j.cover_letter {
                j.cover_letter = c;
                cleaned += 1;
            }
        }
        if cleaned > 0 {
            println!("Removed phone numbers from {cleaned} cover letters");
        }
    }
    db.max_post_age_days = max_age;
    db.dashboard_min_score = p.dashboard_min_score;
    db.jobs.sort_by(|a, b| b.first_seen.cmp(&a.first_seen).then(b.score.cmp(&a.score)));
    db.runs.push(RunLog {
        at: now.format("%Y-%m-%d %H:%M").to_string(),
        found: found_count,
        new: new_count,
        total: db.jobs.len(),
    });
    let keep_runs = db.runs.len().saturating_sub(120);
    db.runs.drain(0..keep_runs);
    db.updated_at = now.to_rfc3339();
    db.next_runs_ist = next_runs_ist();
    db.ai_enabled = groq.is_some();

    if let Some(dir) = std::path::Path::new(&out_path).parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&out_path, serde_json::to_string_pretty(&db)?)?;
    println!("Saved {} jobs ({} new this run) to {}", db.jobs.len(), new_count, out_path);
    Ok(())
}

/// Run link checks concurrently (10 at a time)
async fn futures_join<F: std::future::Future<Output = bool>>(futs: Vec<F>) -> Vec<bool> {
    let mut results = Vec::with_capacity(futs.len());
    let mut iter = futs.into_iter().peekable();
    while iter.peek().is_some() {
        let batch: Vec<F> = iter.by_ref().take(10).collect();
        results.extend(futures::future::join_all(batch).await);
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        assert_eq!(post_age_days("30/10/2026", today), Some(41));
        assert_eq!(post_age_days("4 Dec 2026", today), Some(6));
        assert_eq!(post_age_days("Dec 4, 2026", today), Some(6));
        assert_eq!(post_age_days("Posted on 08-12-2026", today), Some(2));
        assert_eq!(post_age_days("2026-12-08", today), Some(2));
        assert_eq!(post_age_days("3 days ago", today), Some(3));
        assert_eq!(post_age_days("30+ days ago", today), Some(30));
        assert_eq!(post_age_days("", today), None);
    }
    #[test]
    fn phone_scrub() {
        assert_eq!(scrub_phone("Regards,\nSandeep\n+91 9000012345\nme@x.com"), "Regards,\nSandeep\nme@x.com");
        assert_eq!(scrub_phone("Sandeep | Phone: +91 90000 12345 | me@x.com"), "Sandeep | me@x.com");
        assert_eq!(scrub_phone("Sandeep, 9000012345, me@x.com"), "Sandeep, me@x.com");
        assert_eq!(scrub_phone("10+ years, 2026 budget 500000"), "10+ years, 2026 budget 500000");
    }
    #[test]
    fn whole_word_exclude() {
        let text = "senior ml engineer, international team, internal tools";
        assert!(!has_word(text, "intern"));
        assert!(has_word("ml intern wanted", "intern"));
        assert!(has_word("needs 10+ years", "10+ years"));
    }
    fn bcg_cfg() -> BcgConfig {
        serde_json::from_value(json!({
            "places": ["amsterdam", "netherlands"],
            "titles": ["ai", "genai", "data", "machine learning", "analytics"],
            "skip_titles": ["internship", "visiting", "graduates", "erp", "sap", "blockchain"]
        }))
        .unwrap()
    }
    #[test]
    fn bcg_links() {
        let xml = "<urlset><url><loc>https://careers.bcg.com/global/en/job/52234/AI-Tech-Consultant-Amsterdam-BCG-Platinion</loc><lastmod>2026-11-24</lastmod></url>\n<url><loc> https://x.com/a?b=1&amp;c=2 </loc></url></urlset>";
        assert_eq!(
            sitemap_locs(xml),
            vec!["https://careers.bcg.com/global/en/job/52234/AI-Tech-Consultant-Amsterdam-BCG-Platinion", "https://x.com/a?b=1&c=2"]
        );
        let cfg = bcg_cfg();
        let want = |path: &str| bcg_wanted(&format!("https://careers.bcg.com/global/en/{path}"), &cfg);
        assert!(want("job/52234/AI-Tech-Consultant-Amsterdam-BCG-Platinion"));
        assert!(want("job/54588/AI-Tech-Consultant-GenAI-Amsterdam-BCG-Platinion"));
        assert!(want("job/56303/Forward-Deployed-AI-Engineer-Netherlands-BCG-X"));
        assert!(!want("job/57294/Forward-Deployed-AI-Engineer-Internship-Netherlands-BCG-X"));
        assert!(!want("job/38057/AI-Tech-Associate-Graduates-2027-Amsterdam-BCG-Platinion"));
        assert!(!want("job/55612/-Senior-AI-Tech-Architect-Blockchain-Amsterdam-BCG-Platinion"));
        assert!(!want("job/59093/Associate-Netherlands")); // no AI or data word in the title
        assert!(!want("job/777/Senior-AI-Tech-Consultant-Warsaw-BCG-Platinion"));
        assert!(!want("locations/the-netherlands"));
    }
    #[test]
    fn bcg_pages() {
        let html = r#"<meta property="og:description" content="Apply for AI Tech Consultant - Amsterdam | BCG Platinion job with BCG in Amsterdam, Netherlands."/>We're sorry… the job you are trying to apply for has been filled."#;
        let (title, place) = bcg_title_place(html).unwrap();
        assert_eq!(place, "Amsterdam, Netherlands");
        let place = |text: &str| bcg_title_place(&format!(r#"content="Apply for X job with BCG in {text}"/>"#)).unwrap().1;
        assert_eq!(place("Amsterdam, Netherlands. Technology and Engineering at BCG"), "Amsterdam, Netherlands");
        assert_eq!(place("St. Louis, United States. Consulting at BCG"), "St. Louis, United States");
        assert_eq!(bcg_company(&title), ("AI Tech Consultant - Amsterdam".into(), "BCG Platinion".into()));
        assert_eq!(bcg_company("Forward Deployed AI Engineer, Netherlands - BCG X"), ("Forward Deployed AI Engineer, Netherlands".into(), "BCG X".into()));
        assert_eq!(bcg_company("Consultant, Netherlands"), ("Consultant, Netherlands".into(), "BCG".into()));
        assert_eq!(bcg_description(html), None);
        let ld = r#"<script type="application/ld+json">{"@graph":[{"@type":"JobPosting","description":"<p>Who We Are</p><p>What You'll Do</p><p>Build LLM apps</p>"}]}</script>"#;
        assert_eq!(bcg_summary(&bcg_description(ld).unwrap()), "What You'll Do Build LLM apps");
        let page = r#"<script>phApp.ddo = {"jobDetail":{"data":{"job":{"description":"<b>Python</b> and RAG"}}}}; phApp.x = {};</script>"#;
        assert_eq!(bcg_description(page).unwrap(), "Python and RAG");
    }
    #[test]
    fn bcg_stays_while_listed() {
        let mut p: Profile = serde_json::from_str(include_str!("../../profile.json")).unwrap();
        // Fixed values, so editing profile.json can't break this test
        (p.keep_days, p.max_post_age_days, p.require_skill_match) = (10, 10, true);
        (p.core_skills, p.ai_skills) = (vec!["python".into()], vec!["llm".into()]);
        let today = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();
        let job = |source: &str, title: &str, first: &str, last: &str| Job {
            source: source.into(), title: title.into(), first_seen: first.into(), last_seen: last.into(), ..Default::default()
        };
        // Names none of my skills and was found weeks ago, but BCG still lists it
        assert!(keep_job(&p, &job(BCG, "AI Tech Consultant", "2026-11-01", "2026-12-27"), today, true));
        assert!(keep_job(&p, &job(BCG, "AI Tech Consultant", "2026-11-01", "2026-12-24"), today, true));
        assert!(!keep_job(&p, &job(BCG, "AI Tech Consultant", "2026-12-20", "2026-12-23"), today, true));
        // BCG's sitemap couldn't be read: nothing is removed, however old last_seen is
        assert!(keep_job(&p, &job(BCG, "AI Tech Consultant", "2026-11-01", "2026-12-01"), today, false));
        assert!(!keep_job(&p, &job("LinkedIn", "LLM Engineer", "2026-12-01", "2026-12-27"), today, false));
        // Other sources keep the old rules
        assert!(!keep_job(&p, &job("LinkedIn", "AI Tech Consultant", "2026-12-26", "2026-12-27"), today, true));
        assert!(keep_job(&p, &job("LinkedIn", "LLM Engineer", "2026-12-26", "2026-12-27"), today, true));
        assert!(!keep_job(&p, &job("LinkedIn", "LLM Engineer", "2026-12-01", "2026-12-27"), today, true));
    }
    #[test]
    fn workday_skills() {
        let mut p: Profile = serde_json::from_str(include_str!("../../profile.json")).unwrap();
        (p.require_skill_match, p.core_skills, p.ai_skills) = (true, vec!["python".into(), "gcp".into()], vec!["llm".into()]);
        let intro = "About the company. ".repeat(100); // longer than the saved summary
        assert!(workday_skill_match(&p, "AI/ML Engineer 3", &intro));
        assert!(workday_skill_match(&p, "Senior Data AI Lead Engineer - Vice President", &intro));
        assert!(workday_skill_match(&p, "Software Engineer", &format!("{intro} You know Python, LLM tools and GCP.")));
        assert!(!workday_skill_match(&p, "Document Coordinator", &format!("{intro} Follows SOPs and GCP. GCP training.")));
        assert!(!workday_skill_match(&p, "Applications Engineer", &intro));
        assert!(!workday_skill_match(&p, "Maintenance Engineer", "HTML and email")); // "ai" and "ml" inside words

        // The result is saved with the job, so later runs keep it too
        let mut j = Job { title: "Software Engineer".into(), summary: intro, ..Default::default() };
        assert!(!skill_ok(&p, &j));
        assert!(!serde_json::to_string(&j).unwrap().contains("skill_match"));
        j.skill_match = true;
        let j: Job = serde_json::from_str(&serde_json::to_string(&j).unwrap()).unwrap();
        assert!(skill_ok(&p, &j));
    }
    #[test]
    fn workday_urls() {
        assert_eq!(
            workday_parts("https://novartis.wd3.myworkdayjobs.com/en-US/Novartis_Careers/job/x"),
            Some(("https://novartis.wd3.myworkdayjobs.com".into(), "novartis".into(), "Novartis_Careers".into()))
        );
        assert_eq!(
            workday_parts("https://gsk.wd5.myworkdayjobs.com/GSKCareers"),
            Some(("https://gsk.wd5.myworkdayjobs.com".into(), "gsk".into(), "GSKCareers".into()))
        );
        assert_eq!(workday_parts("https://example.com/careers"), None);
        let today = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        assert_eq!(post_age_days("Posted 18 Days Ago", today), Some(18));
        assert_eq!(post_age_days("Posted 30+ Days Ago", today), Some(30));
        assert_eq!(post_age_days("Posted Today", today), Some(0));
        assert_eq!(post_age_days("Posted Yesterday", today), Some(1));
    }
    #[test]
    fn workday_filters() {
        let places: Vec<String> = vec!["india".into(), "chennai".into(), "singapore".into()];
        // Country facet wins over city list
        let f = json!([
            {"facetParameter": "locations", "values": [{"id": "c1", "descriptor": "India - Chennai"}, {"id": "u1", "descriptor": "US - Boston"}]},
            {"facetParameter": "Location_Country", "values": [{"id": "in", "descriptor": "India"}, {"id": "sg", "descriptor": "Singapore"}, {"id": "us", "descriptor": "United States of America"}]}
        ]);
        assert_eq!(workday_location_filter(&f, &places), Some(json!({"Location_Country": ["in", "sg"]})));
        // AstraZeneca style: city list nested under a group
        let f = json!([
            {"facetParameter": "timeType", "values": [{"id": "ft", "descriptor": "Full time"}]},
            {"facetParameter": "locationMainGroup", "values": [{"facetParameter": "locations", "values": [
                {"id": "c1", "descriptor": "India - Chennai"}, {"id": "u1", "descriptor": "US - Gaithersburg"}]}]}
        ]);
        assert_eq!(workday_location_filter(&f, &places), Some(json!({"locations": ["c1"]})));
        // "Indianapolis" is not India
        let f = json!([{"facetParameter": "locations", "values": [{"id": "x", "descriptor": "IN-INDIANAPOLIS"}]}]);
        assert_eq!(workday_location_filter(&f, &places), None);
    }
    #[test]
    fn titles() {
        assert_eq!(tidy_title("Tech Lead - .NET job at StarRez - Instahyre", ""), ("Tech Lead - .NET".into(), "StarRez".into()));
        assert_eq!(tidy_title("Optum hiring Senior Full Stack Engineer (Core .Net) Job in Hyderābād", ""), ("Senior Full Stack Engineer (Core .Net)".into(), "Optum".into()));
        assert_eq!(tidy_title(".NET Lead - Coforge | Naukri.com", "Coforge").0, ".NET Lead - Coforge");
        assert_eq!(
            tidy_title("Senior Agentic AI Engineer – GenAI, LLM, RAG at EazyML — India | LinkedIn Jobs", ""),
            ("Senior Agentic AI Engineer – GenAI, LLM, RAG".into(), "EazyML".into())
        );
        assert_eq!(tidy_title("MLOps / LLMOps Engineer at Irth — India - Jobs - LinkedIn", ""), ("MLOps / LLMOps Engineer".into(), "Irth".into()));
        assert_eq!(
            tidy_title("ML Engineer (Retail Media DS) at ThreatXIntel — Chennai, Tamil Nadu, India", ""),
            ("ML Engineer (Retail Media DS)".into(), "ThreatXIntel".into())
        );
        assert_eq!(
            tidy_title("Senior AI/ ML Engineer at ciklum india – Chennai - Jooble", ""),
            ("Senior AI/ ML Engineer".into(), "ciklum india".into())
        );
        assert!(is_listing_page("Chennai, Tamil Nadu Python pyspark Jobs – 135 Open Jobs Today | SimplyHired", "https://www.simplyhired.co.in/search?q=python"));
        assert!(is_listing_page("ai/ml engineer jobs in guindy, chennai", "https://x.com/a"));
        assert!(!is_listing_page("Senior Machine Learning Engineer - LLM, RAG", "https://www.jobleads.com/in/job/senior-ml"));
    }
}
