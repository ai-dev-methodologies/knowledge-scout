//! `ks discover init` with answers: the time and intake policy a person chooses for their own pool, asked at a terminal
//! or read from a file, and the files written from them. docs/collection-policy.md explains each choice.
use anyhow::{bail, Context, Result};
use ks_core::discovery::config::{from_yaml, DiscoveryConfig, SchedulerConfig, SelectionConfig, Topics, DISCOVERY_TEMPLATE};
use ks_core::discovery::score::{freshness, novelty, reach_days, source_prior, tokenize};
use ks_core::discovery::store::{read_jsonl, Dir, State};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// TEST ONLY: with the value 1, ask although stdin and stdout are not terminals, and echo each line read.
const TEST_ASK_ENV: &str = "KS_TEST_INIT_ASK";
const PAGE: &str = "https://github.com/ai-dev-methodologies/knowledge-scout/blob/main/docs/collection-policy.md";
const POLICY_FILE: &str = "topic-policy.json";
/// `default_current_days` of the written policy: the value in the page's example file.
const DEFAULT_CURRENT_DAYS: u32 = 365;
/// The most days any answer or proposal may be: 27 years, about the age of the web's oldest articles.
const MAX_DAYS: u32 = 10_000;
/// Well under the 255 bytes most file systems allow for a folder name.
const MAX_ID_CHARS: usize = 100;
const MAX_EXPAND: usize = 100;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Pace {
    Fast,
    #[default]
    Between,
    Durable,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum History {
    #[default]
    New,
    Continuous,
}

const DEPLOYED: &str = "one deployment's starting value";

// The proposals and where each comes from. The table in docs/collection-policy.md, the values one deployment started
// from, has no row for `between`.
fn proposed_current(pace: Pace) -> (u32, &'static str) {
    match pace {
        Pace::Fast => (180, DEPLOYED),
        Pace::Between => (DEFAULT_CURRENT_DAYS, "the example value on that page"),
        Pace::Durable => (730, DEPLOYED),
    }
}
fn proposed_window(pace: Pace, history: History) -> (u32, &'static str) {
    match (history, pace) {
        (History::Continuous, _) | (History::New, Pace::Fast) => (90, DEPLOYED),
        (History::New, Pace::Durable) => (180, DEPLOYED),
        (History::New, Pace::Between) => (180, "the longer of one deployment's 90 for fast topics and 180 for durable ones"),
    }
}

/// The answers file. What it leaves out is what Enter would give.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answers {
    topics: Vec<TopicAnswer>,
    threshold: Option<f64>,
    expand_max_per_topic: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TopicAnswer {
    id: String,
    title: String,
    #[serde(default)]
    pace: Pace,
    #[serde(default)]
    history: History,
    current_days: Option<u32>,
    window_days: Option<u32>,
    half_life_days: Option<u32>,
}

/// What was chosen.
pub struct Setup {
    basis: Basis,
    topics: Vec<Chosen>,
    threshold: f64,
    expand: usize,
}

struct Chosen {
    id: String,
    title: String,
    current_days: u32,
    window_days: u32,
    half_life_days: u32,
}

/// `x` without the noise of binary fractions (0.6, not 0.6000000000000001), and not rounded otherwise.
fn num(x: f64) -> f64 {
    (x * 1e12).round() / 1e12
}

/// Whether a poll run now would have a card index, opened as a poll opens it; and what it is, or why there is none.
fn card_index(dir: &Dir, st: &State) -> (bool, String) {
    let (mut index, what) = super::novelty(dir, st);
    // an index answers a listing without words with 0; no index has no answer
    (index.max_similarity("", "").is_some(), what)
}

/// The most N can be for any article. Without a card index it is a constant; with one it reaches 1 when no card is similar.
/// The bonus for a subtopic is left out: only an article that matches it gets one, and less as more are accepted.
fn best_novelty(c: &DiscoveryConfig, index: bool) -> f64 {
    novelty(index.then_some(0.0), c.selection.novelty_neutral, 0.0)
}

/// The most an article of a source nobody has judged yet can score: R and F at 1, N at `n`, P as the engine computes it.
fn ceiling(n: f64) -> f64 {
    n * source_prior(None, None)
}

/// Whether such an article, dated `window` days ago, can still be accepted without a person at `tau`.
fn reaches(window: f64, half_life: f64, n: f64, tau: f64) -> bool {
    freshness(Some(window), half_life, 0.0) * n * source_prior(None, None) >= tau
}

/// The least whole half-life with which `window` can be reached at `tau`.
fn half_life_for(window: f64, n: f64, tau: f64) -> Result<u32, String> {
    let per_day_of_half_life = reach_days(1.0, ceiling(n), tau)
        .ok_or_else(|| format!("at a threshold of {} no article from a source you have not judged is accepted without you, at any age: it scores at most {}", num(tau), num(ceiling(n))))?;
    let h = (window / per_day_of_half_life).ceil().max(1.0);
    // a rounding error can leave the score a hair under tau
    let h = if reaches(window, h, n, tau) { h } else { h + 1.0 };
    (h <= f64::from(MAX_DAYS))
        .then_some(h as u32)
        .ok_or_else(|| format!("at a threshold of {} a {window}-day window needs a half-life of more than {MAX_DAYS} days: give a lower threshold or a shorter window", num(tau)))
}

/// The oldest such an article can be and still be accepted unasked, within the window; `None`: at no age.
fn age_limit(window: f64, half_life: f64, n: f64, tau: f64) -> Option<f64> {
    if reaches(window, half_life, n, tau) {
        Some(window)
    } else {
        reach_days(half_life, ceiling(n), tau).map(f64::floor)
    }
}

/// One note for each topic whose window is out of reach with its half-life at the threshold in effect.
pub fn window_notes(dir: &Dir, st: &State) -> Vec<String> {
    let tau = st.tau_hi();
    let (index, what) = card_index(dir, st);
    let n = best_novelty(&st.config, index);
    let why = if st.config.cards.is_some() && !index { format!("; no card index is counted on ({what})") } else { String::new() };
    st.topics
        .topics
        .iter()
        .filter_map(|t| {
            let window = t.max_age_days?;
            if reaches(window, t.half_life_days, n, tau) {
                return None;
            }
            let limit = match (age_limit(window, t.half_life_days, n, tau), half_life_for(window, n, tau)) {
                (Some(days), Ok(least)) => format!("only up to {days} days old (a half_life_days of {least} or more reaches the window)"),
                (Some(days), Err(_)) => format!("only up to {days} days old"),
                (None, _) => format!("at no age (it scores at most {})", num(ceiling(n))),
            };
            let which = match (index, t.subtopics.is_empty()) {
                (true, _) => " (when no card resembles it)",
                (false, true) => "",
                (false, false) => " (without the gap_bonus of a subtopic)",
            };
            Some(format!(
                "topic {}: max_age_days {window} is out of reach: with half_life_days {} and τ_hi {}, a dated article from a source with no history{which} is accepted without a person {limit}{why}",
                t.id,
                t.half_life_days,
                num(tau)
            ))
        })
        .collect()
}

/// An id names a folder (`ks collect` refuses anything else).
fn check_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty() && id.len() <= MAX_ID_CHARS && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    ok.then_some(()).ok_or_else(|| format!("topic id {id:?}: use letters, digits, - _ and . (not first), at most {MAX_ID_CHARS} characters"))
}

/// Two ids that differ only by case share a folder on some systems.
fn same_id(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn check_title(title: &str) -> Result<(), String> {
    let ok = super::clean(title) == title && !tokenize(title).is_empty();
    ok.then_some(()).ok_or_else(|| format!("title {title:?}: it needs a word to match, and no control characters"))
}

fn check_threshold(tau: f64, b: &Basis) -> Result<(), String> {
    let (lo, most) = (b.st.config.selection.tau_lo, num(ceiling(b.novelty())));
    (tau > lo && tau < most)
        .then_some(())
        .ok_or_else(|| format!("threshold {tau}: give a number above {lo} and below {most} (at {lo} an article is rejected, and one from a source you have not judged scores at most {most})"))
}

fn check_days(days: u32) -> Result<(), String> {
    (1..=MAX_DAYS).contains(&days).then_some(()).ok_or_else(|| format!("give a whole number of days, 1 to {MAX_DAYS}"))
}

fn check_expand(n: usize) -> Result<(), String> {
    (n <= MAX_EXPAND).then_some(()).ok_or_else(|| format!("give a number from 0 to {MAX_EXPAND}, 0 for off"))
}

/// What the directory holds already, and so what the answers must fit.
struct Basis {
    /// The settings of a discovery.yaml that is there, else the defaults; and the calibration rows.
    st: State,
    kept: bool,
    /// `card_index` for those settings.
    index: (bool, String),
}

impl Basis {
    /// Refuses a directory where the answers could not take effect.
    fn read(path: &Path) -> Result<Basis> {
        let there: Vec<&str> = ["topics.yaml", POLICY_FILE].into_iter().filter(|f| path.join(f).exists()).collect();
        if !there.is_empty() {
            bail!(
                "{} already holds {}. The answers go into new files that fit one another, and init never changes a file that exists. Nothing was written. \
                 Edit the files by hand ({PAGE} shows each setting and the policy file), or give a new --dir and copy what you want. \
                 --no-ask asks nothing and only adds a missing discovery.yaml or topics.yaml",
                path.display(),
                there.join(" and ")
            );
        }
        let dir = Dir::new(path);
        let kept = dir.config().exists();
        let mut st = State::new(if kept { DiscoveryConfig::load(&dir.config())? } else { DiscoveryConfig::default() }, Topics::default());
        st.calibration = read_jsonl(&dir.calibration(), &mut st.warnings)?;
        for w in &st.warnings {
            eprintln!("ks discover: warning: {w}");
        }
        let index = card_index(&dir, &st);
        let b = Basis { st, kept, index };
        if let Some(tau) = b.threshold() {
            half_life_for(1.0, b.novelty(), tau).map_err(|why| {
                anyhow::anyhow!("{} But {why}. Nothing was written. Lower tau_hi in discovery.yaml (move calibration.jsonl aside if it is there) or give a new --dir", b.notes().join(" "))
            })?;
        }
        Ok(b)
    }

    /// The threshold in effect, when a file sets it already.
    fn threshold(&self) -> Option<f64> {
        (self.kept || !self.st.calibration.is_empty()).then(|| self.st.tau_hi())
    }

    fn novelty(&self) -> f64 {
        best_novelty(&self.st.config, self.index.0)
    }

    /// What is there already and what it settles.
    fn notes(&self) -> Vec<String> {
        let mut v = vec![];
        if self.kept {
            let s = &self.st.config;
            v.push(format!(
                "discovery.yaml is there already and is kept as it is: its threshold {} and its tag expansion of {} channels per topic stand.",
                num(s.selection.tau_hi),
                s.scheduler.expand_max_per_topic
            ));
            if s.cards.is_some() && !self.index.0 {
                v.push(format!("No card index is counted on ({}): novelty is fixed at {}.", self.index.1, num(self.novelty())));
            }
        }
        if let Some(c) = self.st.calibration.last() {
            v.push(format!("The last row of calibration.jsonl sets the threshold to {} whatever discovery.yaml says.", num(c.tau_hi_new)));
        }
        v
    }
}

pub fn from_file(path: &Path, dir: &Path) -> Result<Setup> {
    let basis = Basis::read(dir)?;
    let at = || format!("answers file {}", path.display());
    let text = std::fs::read_to_string(path).with_context(at)?;
    parse(&text, basis).with_context(at)
}

fn parse(text: &str, basis: Basis) -> Result<Setup> {
    let msg = anyhow::Error::msg::<String>;
    let a: Answers = from_yaml(text)?;
    if a.topics.is_empty() {
        bail!("at least one topic is needed");
    }
    let n = basis.novelty();
    let threshold = match (basis.threshold(), a.threshold) {
        (Some(set), Some(t)) if num(set) != num(t) => bail!("threshold {t}: leave it out. {}", basis.notes().join(" ")),
        (Some(set), _) => set,
        (None, t) => t.unwrap_or(SelectionConfig::default().tau_hi),
    };
    if basis.threshold().is_none() {
        check_threshold(threshold, &basis).map_err(msg)?;
    }
    let kept_expand = basis.kept.then_some(basis.st.config.scheduler.expand_max_per_topic);
    let expand = match (kept_expand, a.expand_max_per_topic) {
        (Some(set), Some(x)) if set != x => bail!("expand_max_per_topic {x}: leave it out. {}", basis.notes().join(" ")),
        (Some(set), _) => set,
        (None, x) => x.unwrap_or(0),
    };
    if kept_expand.is_none() {
        check_expand(expand).map_err(|why| msg(format!("expand_max_per_topic: {why}")))?;
    }
    let mut topics: Vec<Chosen> = vec![];
    for t in a.topics {
        check_id(&t.id).map_err(msg)?;
        check_title(&t.title).map_err(msg)?;
        if topics.iter().any(|x| same_id(&x.id, &t.id)) {
            bail!("topic {} is there twice (upper and lower case count as the same)", t.id);
        }
        for (name, v) in [("current_days", t.current_days), ("window_days", t.window_days), ("half_life_days", t.half_life_days)] {
            v.map_or(Ok(()), check_days).map_err(|why| msg(format!("topic {}: {name}: {why}", t.id)))?;
        }
        let window_days = t.window_days.unwrap_or_else(|| proposed_window(t.pace, t.history).0);
        topics.push(Chosen {
            current_days: t.current_days.unwrap_or_else(|| proposed_current(t.pace).0),
            window_days,
            half_life_days: match t.half_life_days {
                Some(h) => h,
                None => half_life_for(window_days.into(), n, threshold).map_err(|why| msg(format!("topic {}: {why}", t.id)))?,
            },
            id: t.id,
            title: t.title,
        });
    }
    Ok(Setup { basis, topics, threshold, expand })
}

/// The questions, when a person runs the command: stdin and stdout are terminals, and it is no CI job. `None`: nobody
/// to ask.
pub fn ask_at_terminal(dir: &Path) -> Result<Option<Setup>> {
    let ci = std::env::var_os("CI").is_some_and(|v| !v.is_empty());
    let test = std::env::var_os(TEST_ASK_ENV).is_some_and(|v| v == "1");
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if ci || !(test || terminal) {
        return Ok(None);
    }
    ask(&mut Asker { input: std::io::stdin().lock(), echo: test }, Basis::read(dir)?).map(Some)
}

struct Asker<R> {
    input: R,
    echo: bool,
}

impl<R: BufRead> Asker<R> {
    /// One trimmed line after `prompt`. The end of the input ends the command, before anything is written.
    fn line(&mut self, prompt: &str) -> Result<String> {
        print!("  {prompt}: ");
        std::io::stdout().flush()?;
        let mut s = String::new();
        if self.input.read_line(&mut s)? == 0 {
            println!();
            bail!("the input ended before the last question: nothing was written");
        }
        let s = s.trim().to_string();
        if self.echo {
            println!("{s}");
        }
        Ok(s)
    }

    /// Asked again until `parse` takes the line; Enter is `default`.
    fn ask<T>(&mut self, prompt: &str, default: &str, parse: impl Fn(&str) -> Result<T, String>) -> Result<T> {
        loop {
            let s = self.line(&format!("{prompt} [{default}]"))?;
            match parse(if s.is_empty() { default } else { &s }) {
                Ok(v) => return Ok(v),
                Err(why) => println!("  {why}"),
            }
        }
    }

    fn days(&mut self, prompt: &str, default: u32, check: impl Fn(u32) -> Result<(), String>) -> Result<u32> {
        self.ask(prompt, &default.to_string(), |s| {
            let days = s.parse().unwrap_or(0);
            check_days(days).and_then(|()| check(days)).map(|()| days)
        })
    }
}

/// `framework-releases` is proposed the title `Framework releases`.
fn title_of(id: &str) -> String {
    let words = id.replace(['-', '_', '.'], " ");
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

fn ask<R: BufRead>(a: &mut Asker<R>, basis: Basis) -> Result<Setup> {
    let tau_default = SelectionConfig::default().tau_hi;
    let n = basis.novelty();
    let undated = basis.st.config.selection.unknown_age_days;
    println!("ks discover init: what to take in, and how long it counts. Enter accepts the value in [brackets].");
    println!("The proposals are starting values to revise, not correct answers, and each says where it comes from.");
    println!("Nothing is written before the last answer. Why each choice matters: {PAGE}");
    let notes = basis.notes();
    if !notes.is_empty() {
        println!();
        for note in &notes {
            println!("{note}");
        }
        println!("What follows is fitted to that, and what is settled is not asked. To choose anew, stop here (Ctrl-C) and give");
        println!("another --dir.");
    }

    println!("\nTopics to set up now (more can go into topics.yaml later). The id names the topic's folder and its key in");
    println!("the topic policy. The title is also its first keyword, matched as an exact phrase: the same words in a row. An");
    println!("article that matches no keyword is rejected, and ks remembers it: a keyword added later does not bring it back.");
    let mut named: Vec<(String, String)> = vec![];
    loop {
        let id = if named.is_empty() {
            a.ask("Topic id", "example-topic", |s| check_id(s).map(|()| s.to_string()))?
        } else {
            let s = a.line("Another topic id (Enter to finish)")?;
            if s.is_empty() {
                break;
            }
            if let Err(why) = check_id(&s) {
                println!("  {why}");
                continue;
            }
            s
        };
        if let Some((x, _)) = named.iter().find(|(x, _)| same_id(x, &id)) {
            println!("  {x} is there already (upper and lower case count as the same)");
            continue;
        }
        let title = a.ask("Title", &title_of(&id), |s| check_title(s).map(|()| s.to_string()))?;
        named.push((id, title));
    }

    let mut chosen: Vec<(String, String, u32, u32)> = vec![];
    for (id, title) in named {
        println!("\n{id}: how fast does its advice go stale? This sets the currency limit, past which a search tells the reader");
        println!("to check a card: shorter flags more cards, longer lets old claims pass.");
        let pace = a.ask("fast, durable or between", "between", |s| match s.to_ascii_lowercase().as_str() {
            "fast" => Ok(Pace::Fast),
            "durable" => Ok(Pace::Durable),
            "between" => Ok(Pace::Between),
            _ => Err("answer fast, durable or between".into()),
        })?;
        let (days, from) = proposed_current(pace);
        let current = a.days(&format!("currency limit in days, {from}"), days, |_| Ok(()))?;
        println!("{id}: do you already hold its past articles? This sets the collection window, the oldest a dated article may be:");
        println!("a longer one takes in more, at a fetch and a card each. An article without a date passes the window and is");
        println!("scored as {undated} days old, whatever its real age.");
        let history = a.ask("new (backfill it) or continuous (collected already)", "new", |s| match s.to_ascii_lowercase().as_str() {
            "new" => Ok(History::New),
            "continuous" => Ok(History::Continuous),
            _ => Err("answer new or continuous".into()),
        })?;
        let (days, from) = proposed_window(pace, history);
        let window = a.days(&format!("collection window in days, {from}"), days, |w| basis.threshold().map_or(Ok(()), |tau| half_life_for(w.into(), n, tau).map(|_| ())))?;
        chosen.push((id, title, current, window));
    }

    let threshold = match basis.threshold() {
        Some(tau) => tau,
        None => {
            println!("\nAcceptance threshold: an article scoring at or above it is collected without asking you. Lowering it accepts more");
            println!("(one deployment: 0.45 instead of 0.55 turned 45 listed articles a day into 167, before any cap). Your answers on");
            println!("audit samples can move it later.");
            a.ask("threshold, the engine's default", &tau_default.to_string(), |s| {
                let tau = s.parse::<f64>().map_err(|_| format!("give a number, for example {tau_default}"))?;
                check_threshold(tau, &basis)?;
                chosen.iter().try_for_each(|c| half_life_for(c.3.into(), n, tau).map(|_| ()))?;
                Ok(tau)
            })?
        }
    };

    let (tau, most, p) = (num(threshold), num(ceiling(n)), source_prior(None, None));
    println!("\nHalf-life: how fast an article's score falls with age. Longer lets more old articles in and favors new ones less;");
    println!("shorter cuts the window short. An article from a source you have not judged scores at most {most}: source {p} times");
    println!(
        "novelty {}, {}. To reach a window of W days it needs at least W / log2({most} / {tau}) days,",
        num(n),
        if basis.index.0 { "when no card resembles it" } else { "fixed without a card index" }
    );
    println!("which is what is proposed. The engine's own default is 90.");
    let mut topics = vec![];
    for (id, title, current_days, window_days) in chosen {
        let window = f64::from(window_days);
        let derived = half_life_for(window, n, threshold).map_err(anyhow::Error::msg)?;
        let mut half_life = a.days(&format!("{id}: a {window_days}-day window needs a half-life of at least {derived} days"), derived, |_| Ok(()))?;
        if let Some(limit) = age_limit(window, half_life.into(), n, threshold).filter(|limit| *limit < window) {
            println!("  With a half-life of {half_life} days a dated article from a source you have not judged is accepted without you");
            println!("  only up to {limit} days old, not {window_days}.");
            let yes = a.line(&format!("Keep {half_life} anyway? (y/N)"))?;
            if !matches!(yes.to_ascii_lowercase().as_str(), "y" | "yes") {
                println!("  Keeping {derived} days.");
                half_life = derived;
            }
        }
        topics.push(Chosen { id, title, current_days, window_days, half_life_days: half_life });
    }

    let expand = if basis.kept {
        basis.st.config.scheduler.expand_max_per_topic
    } else {
        let engine = SchedulerConfig::default().expand_max_per_topic;
        println!("\nAutomatic tag expansion: discovery can add channels from tags common among accepted articles. A broad tag can join");
        println!("many topics and flood the intake, so the page advises off. The engine's own default is {engine} per topic.");
        a.ask("channels to add per topic, 0 for off", "0", |s| {
            let n = s.parse().unwrap_or(usize::MAX);
            check_expand(n).map(|()| n)
        })?
    };
    println!();
    Ok(Setup { basis, topics, threshold, expand })
}

/// `text` with the value of its `  <key>: <value>` line replaced; a comment keeps its column.
fn set(text: &str, key: &str, value: &str) -> String {
    let head = format!("  {key}: ");
    text.split_inclusive('\n')
        .map(|line| match line.strip_prefix(&head) {
            Some(rest) => match rest.find('#') {
                Some(i) => format!("{:<w$} {}", format!("{head}{value}"), &rest[i..], w = head.len() + i - 1),
                None => format!("{head}{value}\n"),
            },
            None => line.to_string(),
        })
        .collect()
}

fn discovery_yaml(s: &Setup) -> String {
    let d = SelectionConfig::default();
    // the template's first line says that every value is the default
    let (_, settings) = DISCOVERY_TEMPLATE.split_once('\n').expect("the template has lines");
    let mut text = format!(
        "# ks discover settings, written by `ks discover init` from your answers. Deleting a line restores the engine's default,\n\
         # which can differ from the value here.\n{settings}"
    );
    if s.threshold != d.tau_hi {
        text = set(&text, "tau_hi", &s.threshold.to_string());
        if s.threshold < d.tau_hi_min {
            text = set(&text, "tau_hi_min", &s.threshold.to_string());
        }
    }
    set(&text, "expand_max_per_topic", &format!("{:<18} # channels added per topic from common tags; 0 adds none", s.expand))
}

fn topics_yaml(s: &Setup) -> String {
    let mut text = "# Topics approved by a person. ks reads this file and never writes it.\n\
        # Written by `ks discover init` from your answers: starting values, to be revised.\ntopics:\n"
        .to_string();
    for t in &s.topics {
        // a JSON string is a YAML double-quoted string
        let (id, title) = (Value::from(t.id.as_str()), Value::from(t.title.as_str()));
        let (half_life, window) = (t.half_life_days, t.window_days);
        let _ = write!(
            text,
            r#"  - id: {id}
    title: {title}
    purpose: Replace with what this topic is for and what a good article looks like
    weight: 1.0              # w_t
    half_life_days: {half_life:<8} # F halves every {half_life} days of age
    max_age_days: {window:<10} # older dated articles are rejected; an undated one passes
    languages: [en, ko]      # by script: an article mostly in neither Latin letters nor Hangul is rejected
    keywords:
      core: [{title}]   # add the phrases an article is about; one that matches none is rejected, for good
      adjacent: []
      exclude: []
    subtopics: []
    # Opt in: enable a provider in discovery.yaml, then add a channel it serves, for example
    #   - {{kind: brave.search, arg: '"your search words"'}}
    channels: []
"#
        );
    }
    text
}

fn policy_json(s: &Setup) -> String {
    let topics: Map<String, Value> = s.topics.iter().map(|t| (t.id.clone(), json!({"current_days": t.current_days}))).collect();
    format!("{:#}\n", json!({"version": 1, "default_current_days": DEFAULT_CURRENT_DAYS, "topics": topics}))
}

/// A word for a POSIX shell.
fn shell_word(s: &str) -> String {
    if s.chars().all(|c| c.is_alphanumeric() || "/._-".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// All of `files`, or none of them: each is written in full under a temporary name first, and an error removes what this
/// call made. A process killed between two renames can still leave a part.
fn write_all(dir: &Path, files: &[(&str, String)]) -> Result<()> {
    let tmp = |name: &str| dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut made: Vec<PathBuf> = vec![];
    let mut write = || -> Result<()> {
        for (name, text) in files {
            made.push(tmp(name));
            if !super::create_new(&tmp(name), text)? {
                bail!("{}: left by a run that was killed, removed now; run init again", tmp(name).display());
            }
        }
        for (name, _) in files {
            let p = dir.join(name);
            // an empty file of ours takes the name, so that the rename never replaces somebody else's
            if !super::create_new(&p, "")? {
                bail!("{}: it is there already", p.display());
            }
            made.push(p.clone());
            std::fs::rename(tmp(name), &p).with_context(|| format!("{}: cannot write", p.display()))?;
        }
        Ok(())
    };
    let done = write();
    if done.is_err() {
        for p in &made {
            let _ = std::fs::remove_file(p);
        }
    }
    done
}

/// Writes the files that are not there yet and prints what was chosen.
pub fn write(dir: &Path, s: &Setup) -> Result<()> {
    let mut files = vec![("topics.yaml", topics_yaml(s)), (POLICY_FILE, policy_json(s))];
    Topics::parse(&files[0].1)?;
    if !s.basis.kept {
        let text = discovery_yaml(s);
        DiscoveryConfig::parse(&text)?;
        files.insert(0, ("discovery.yaml", text));
    }
    std::fs::create_dir_all(dir).with_context(|| format!("{}: cannot create", dir.display()))?;
    write_all(dir, &files)?;
    println!("{}:", dir.display());
    for (name, _) in &files {
        println!("  wrote {name}");
    }
    for note in s.basis.notes() {
        println!("  {note}");
    }

    let n = s.basis.novelty();
    let id_width = s.topics.iter().map(|t| t.id.len()).max().unwrap_or(0).max("topic".len());
    println!("\n{:<id_width$}  {:<11}  {:<11}  {:<19}  currency limit", "topic", "window", "half-life", "effective age limit");
    let mut short = vec![];
    for t in &s.topics {
        let (window, half_life) = (f64::from(t.window_days), t.half_life_days);
        let limit = age_limit(window, half_life.into(), n, s.threshold).expect("the threshold was checked to be in reach of a new source");
        let days = |n: &dyn std::fmt::Display| format!("{n} days");
        println!("{:<id_width$}  {:<11}  {:<11}  {:<19}  {}", t.id, days(&t.window_days), days(&half_life), days(&limit), days(&t.current_days));
        if limit < window {
            short.push(format!("{}: a half-life of {half_life} days puts the window out of reach: the effective age limit is {limit} days, not {window}.", t.id));
        }
    }
    for note in &short {
        println!("{note}");
    }
    let (tau, undated) = (num(s.threshold), s.basis.st.config.selection.unknown_age_days);
    println!("The effective age limit is the oldest a dated article from a source you have not judged can be and still be");
    println!("accepted without you (threshold {tau}). It is an upper bound: it takes the article as fully relevant, and real ones");
    println!("score lower and stop earlier.");
    if s.basis.index.0 {
        println!("It counts on the card index and takes an article that no card resembles: one that a card resembles stops earlier.");
    }
    println!("An article without a date passes the window and is scored as {undated} days old, whatever its real age.");
    for t in s.topics.iter().filter(|t| !reaches(undated, t.half_life_days.into(), n, s.threshold)) {
        println!("{}: an article without a date from such a source is not accepted without you: it scores under the threshold and at best", t.id);
        println!("goes to review.");
    }
    println!("Cards of a topic the policy does not list stay current {DEFAULT_CURRENT_DAYS} days.");

    println!("\nNothing is polled yet. Before you enable a provider in discovery.yaml and add channels in topics.yaml:");
    println!("- Add keywords. With the title as the only keyword, relevance can hold every score under the threshold, whatever the");
    println!("  age: the more listed articles carry a phrase, the less it counts. Several phrases that good articles use raise it.");
    println!("  Each is matched as an exact phrase. An article that matches none is rejected, and ks remembers it: a keyword");
    println!("  added later does not bring it back.");
    println!("- Check the languages. Each topic has languages: [en, ko], told apart by script: an article mostly in neither Latin");
    println!("  letters nor Hangul is rejected and remembered too.");
    println!("- For a backfill, widen the provider's own date limit too: by default brave asks only for the past week");
    println!("  (api.freshness: pw; py is a year) and google for the last 7 days (window_days: 7), whatever the collection window.");
    println!("\nks does not enforce a daily cap per topic, and does not check an article's date again after the fetch.");
    println!("Both are yours to add: {PAGE}");
    println!("These are starting values to revise, not correct answers. `ks discover stats` shows how they work out.");
    let policy = std::path::absolute(dir.join(POLICY_FILE))?;
    println!("For searches to mark cards past their currency limit, start the server with the policy:");
    println!("  ks mcp serve --data <data> --topic-policy {}", shell_word(&policy.display().to_string()));
    Ok(())
}
