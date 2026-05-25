use std::{collections::HashMap, fs, io, path::{Path, PathBuf}, process::Stdio, time::Duration};

use anyhow::Result;
use crossterm::{event::{self, Event, KeyCode}, execute, terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode}};
use ratatui::{prelude::*, widgets::*};
use serde::Deserialize;
use tokio::{io::{AsyncBufReadExt, BufReader}, process::Command, sync::mpsc};

#[derive(Debug, Clone, Deserialize)]
struct CrateSummary {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    max_version: String,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    documentation: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(skip)]
    score: u64,
    #[serde(skip)]
    matched_by: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse { crates: Vec<CrateSummary> }

#[derive(Debug, Deserialize)]
struct CrateResponse { #[serde(rename = "crate")] krate: CrateSummary }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode { Crates, LocalDocs, DocView }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus { Search, Results }

enum JobEvent {
    Line(String),
    Done { crate_name: String, path: Result<PathBuf, String>, status: String },
}

struct DocJob {
    crate_name: String,
    spinner_tick: usize,
    latest_line: String,
    rx: mpsc::UnboundedReceiver<JobEvent>,
}

struct App {
    mode: Mode,
    query: String,
    results: Vec<CrateSummary>,
    selected: usize,
    detail: Option<CrateSummary>,
    local_docs: Vec<PathBuf>,
    status: String,
    doc_title: String,
    doc_text: String,
    doc_scroll: u16,
    focus: Focus,
    doc_find_active: bool,
    doc_find_query: String,
    doc_matches: Vec<usize>,
    doc_match_index: usize,
    doc_job: Option<DocJob>,
}

impl App {
    fn new() -> Self {
        Self { mode: Mode::Crates, query: String::new(), results: vec![], selected: 0, detail: None, local_docs: find_local_docs(), status: "Type a crate search, Enter to search, Tab to move focus, l for local docs, q to quit".into(), doc_title: String::new(), doc_text: String::new(), doc_scroll: 0, focus: Focus::Search, doc_find_active: false, doc_find_query: String::new(), doc_matches: vec![], doc_match_index: 0, doc_job: None }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut terminal = setup_terminal()?;
    let mut app = App::new();
    let res = run(&mut terminal, &mut app).await;
    restore_terminal()?;
    res
}

async fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    loop {
        poll_doc_job(app);
        terminal.draw(|f| ui(f, app))?;
        if !event::poll(Duration::from_millis(100))? { continue; }
        if let Event::Key(key) = event::read()? {
            match key.code {
                KeyCode::Char('q') if !(app.mode == Mode::Crates && app.focus == Focus::Search) && !(app.mode == Mode::DocView && app.doc_find_active) => return Ok(()),
                KeyCode::Esc if app.mode == Mode::DocView && app.doc_find_active => app.doc_find_active = false,
                KeyCode::Esc if app.mode == Mode::DocView => app.mode = Mode::Crates,
                KeyCode::Esc if app.mode == Mode::Crates && app.focus == Focus::Search => app.focus = Focus::Results,
                KeyCode::Esc => return Ok(()),
                KeyCode::Tab if app.mode == Mode::Crates => app.focus = if app.focus == Focus::Search { Focus::Results } else { Focus::Search },
                KeyCode::Char('/') if app.mode == Mode::Crates && app.focus == Focus::Results => app.focus = Focus::Search,
                KeyCode::Char('l') if app.mode == Mode::Crates && app.focus == Focus::Results => { app.mode = Mode::LocalDocs; app.selected = 0; },
                KeyCode::Char('c') if app.mode == Mode::LocalDocs => { app.mode = Mode::Crates; app.focus = Focus::Results; app.selected = 0; },
                KeyCode::Char(c) if app.mode == Mode::Crates && app.focus == Focus::Search => { app.query.push(c); app.detail = None; }
                KeyCode::Backspace if app.mode == Mode::Crates && app.focus == Focus::Search => { app.query.pop(); app.detail = None; }
                KeyCode::Enter if app.mode == Mode::Crates && app.focus == Focus::Search => { search(app).await; app.focus = Focus::Results; },
                KeyCode::Enter if app.mode == Mode::Crates && app.focus == Focus::Results => view_selected_docs(app).await,
                KeyCode::Char('/') if app.mode == Mode::DocView && !app.doc_find_active => start_doc_find(app),
                KeyCode::Enter if app.mode == Mode::DocView && app.doc_find_active => finish_doc_find(app),
                KeyCode::Backspace if app.mode == Mode::DocView && app.doc_find_active => { app.doc_find_query.pop(); update_doc_matches(app); },
                KeyCode::Char(c) if app.mode == Mode::DocView && app.doc_find_active => { app.doc_find_query.push(c); update_doc_matches(app); },
                KeyCode::Char('n') if app.mode == Mode::DocView => next_doc_match(app),
                KeyCode::Char('N') if app.mode == Mode::DocView => prev_doc_match(app),
                KeyCode::Down if app.mode == Mode::DocView => app.doc_scroll = app.doc_scroll.saturating_add(3),
                KeyCode::Up if app.mode == Mode::DocView => app.doc_scroll = app.doc_scroll.saturating_sub(3),
                KeyCode::Down if app.mode != Mode::Crates || app.focus == Focus::Results => { let len = current_len(app); if len > 0 { app.selected = (app.selected + 1).min(len - 1); } }
                KeyCode::Up if app.mode != Mode::Crates || app.focus == Focus::Results => { app.selected = app.selected.saturating_sub(1); }
                KeyCode::Char('d') if app.mode == Mode::Crates && app.focus == Focus::Results => fetch_detail(app).await,
                KeyCode::Char('o') if app.mode == Mode::Crates && app.focus == Focus::Results => view_selected_docs(app).await,
                KeyCode::Char('o') if app.mode == Mode::LocalDocs => open_local_doc(app),
                _ => {}
            }
        }
    }
}

fn poll_doc_job(app: &mut App) {
    let Some(mut job) = app.doc_job.take() else { return; };
    job.spinner_tick = job.spinner_tick.wrapping_add(1);
    let mut done = false;

    while let Ok(event) = job.rx.try_recv() {
        match event {
            JobEvent::Line(line) => job.latest_line = line,
            JobEvent::Done { crate_name, path, status } => {
                done = true;
                match path {
                    Ok(path) => load_doc_file(app, &crate_name, &path, &status),
                    Err(err) => show_error_doc(app, "Doc generation failed", &err),
                }
            }
        }
    }

    if !done { app.doc_job = Some(job); }
}

fn ui(f: &mut Frame<'_>, app: &App) {
    let chunks = Layout::vertical([Constraint::Length(3), Constraint::Min(0), Constraint::Length(3)]).split(f.area());
    let title = match app.mode {
        Mode::Crates if app.focus == Focus::Search => "Crates.io discovery [SEARCH FOCUS]",
        Mode::Crates => "Crates.io discovery [RESULTS FOCUS]",
        Mode::LocalDocs => "Local rustdoc",
        Mode::DocView => "Docs",
    };
    let search_border = if app.mode == Mode::Crates && app.focus == Focus::Search { Color::Yellow } else { Color::DarkGray };
    f.render_widget(Paragraph::new(app.query.as_str()).block(Block::bordered().title(title).border_style(Style::default().fg(search_border))), chunks[0]);

    match app.mode {
        Mode::Crates => draw_crates(f, chunks[1], app),
        Mode::LocalDocs => draw_local_docs(f, chunks[1], app),
        Mode::DocView => draw_doc_view(f, chunks[1], app),
    }
    let footer = if let Some(job) = &app.doc_job {
        let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        format!("{} Generating docs for {}  │  {}", frames[job.spinner_tick % frames.len()], job.crate_name, job.latest_line)
    } else {
        format!("{}  │  {}", keybinds(app), app.status)
    };
    f.render_widget(Paragraph::new(footer).block(Block::bordered().title("Keys / Status").border_style(Style::default().fg(Color::Blue))), chunks[2]);
}

fn keybinds(app: &App) -> String {
    match app.mode {
        Mode::Crates if app.focus == Focus::Search => "type query • Enter search • Tab results • Esc cancel focus".into(),
        Mode::Crates => "↑/↓ select • Enter/o docs • d details • / search • l local docs • Tab search • q/Esc quit".into(),
        Mode::LocalDocs => "↑/↓ select • o preview local index • c crate results • q/Esc quit".into(),
        Mode::DocView if app.doc_find_active => format!("Find: /{}  • Enter keep • Esc cancel • matches {}", app.doc_find_query, match_count(app)),
        Mode::DocView => format!("↑/↓ scroll • / find • n next • N prev • Esc back • q quit • matches {}", match_count(app)),
    }
}

fn match_count(app: &App) -> String {
    if app.doc_find_query.is_empty() {
        "-".into()
    } else if app.doc_matches.is_empty() {
        "0/0".into()
    } else {
        format!("{}/{}", app.doc_match_index + 1, app.doc_matches.len())
    }
}

fn draw_crates(f: &mut Frame<'_>, area: Rect, app: &App) {
    let cols = Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).split(area);
    let items: Vec<ListItem> = app.results.iter().enumerate().map(|(i, c)| {
        let marker = if i == app.selected { "> " } else { "  " };
        ListItem::new(format!("{marker}{}  v{}  score:{}  ↓{}\n{}", c.name, c.max_version, c.score, c.downloads, c.description.clone().unwrap_or_default()))
    }).collect();
    let result_title = if app.focus == Focus::Results {
        "Results [focused]"
    } else {
        "Results (Tab to focus results)"
    };
    let result_border = if app.mode == Mode::Crates && app.focus == Focus::Results { Color::Yellow } else { Color::DarkGray };
    f.render_widget(List::new(items).block(Block::bordered().title(result_title).border_style(Style::default().fg(result_border))), cols[0]);
    let text = app.detail.as_ref().or_else(|| app.results.get(app.selected)).map(crate_text).unwrap_or_else(|| "Search crates.io to discover packages. Reading docs should happen locally later.".into());
    let details_border = if app.mode == Mode::Crates && app.focus == Focus::Results { Color::Cyan } else { Color::DarkGray };
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(Block::bordered().title("Details").border_style(Style::default().fg(details_border))), cols[1]);
}

fn draw_local_docs(f: &mut Frame<'_>, area: Rect, app: &App) {
    let items: Vec<ListItem> = app.local_docs.iter().enumerate().map(|(i, p)| {
        let marker = if i == app.selected { "> " } else { "  " };
        ListItem::new(format!("{marker}{}", p.display()))
    }).collect();
    f.render_widget(List::new(items).block(Block::bordered().title("Detected docs (o opens index for now)").border_style(Style::default().fg(Color::Yellow))), area);
}

fn draw_doc_view(f: &mut Frame<'_>, area: Rect, app: &App) {
    let lines = highlighted_doc_lines(app);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((app.doc_scroll, 0))
            .block(Block::bordered().title(format!("{} (↑/↓ scroll, Esc back)", app.doc_title)).border_style(Style::default().fg(Color::Yellow))),
        area,
    );
}

fn highlighted_doc_lines(app: &App) -> Vec<Line<'static>> {
    let query = app.doc_find_query.trim();
    if query.is_empty() {
        return app.doc_text.lines().map(|line| Line::from(line.to_string())).collect();
    }

    let query_lower = query.to_lowercase();
    let current_line = app.doc_matches.get(app.doc_match_index).copied();

    app.doc_text
        .lines()
        .enumerate()
        .map(|(line_no, line)| {
            let line_lower = line.to_lowercase();
            if !line_lower.contains(&query_lower) {
                return Line::from(line.to_string());
            }

            let mut spans = Vec::new();
            let mut cursor = 0;
            let highlight_style = if Some(line_no) == current_line {
                Style::default().fg(Color::Black).bg(Color::LightGreen).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Black).bg(Color::Yellow)
            };

            for (start, _) in line_lower.match_indices(&query_lower) {
                let end = start + query_lower.len();
                if start > cursor {
                    spans.push(Span::raw(line[cursor..start].to_string()));
                }
                spans.push(Span::styled(line[start..end].to_string(), highlight_style));
                cursor = end;
            }

            if cursor < line.len() {
                spans.push(Span::raw(line[cursor..].to_string()));
            }

            Line::from(spans)
        })
        .collect()
}

async fn search(app: &mut App) {
    let q = app.query.trim();
    if q.is_empty() { return; }

    let queries = discovery_queries(q);
    app.status = format!("Discovery search: {}", queries.join(" | "));

    let client = reqwest::Client::new();
    let mut merged: HashMap<String, CrateSummary> = HashMap::new();
    let mut errors = vec![];

    for (query_index, query) in queries.iter().enumerate() {
        let response = client
            .get("https://crates.io/api/v1/crates")
            .query(&[("q", query.as_str()), ("per_page", "20")])
            .header("User-Agent", "rustle/0.1")
            .send()
            .await;

        match response {
            Ok(resp) => match resp.json::<SearchResponse>().await {
                Ok(body) => {
                    for (rank, mut krate) in body.crates.into_iter().enumerate() {
                        let score = score_crate(q, query, query_index, rank, &krate);
                        let entry = merged.entry(krate.name.clone()).or_insert_with(|| {
                            krate.score = 0;
                            krate.matched_by = vec![];
                            krate
                        });
                        entry.score = entry.score.saturating_add(score);
                        if !entry.matched_by.iter().any(|m| m == query) {
                            entry.matched_by.push(query.clone());
                        }
                    }
                }
                Err(e) => errors.push(e.to_string()),
            },
            Err(e) => errors.push(e.to_string()),
        }
    }

    let mut results: Vec<_> = merged.into_values().collect();
    results.sort_by_key(|c| std::cmp::Reverse((c.score, c.downloads)));
    results.truncate(50);

    app.results = results;
    app.selected = 0;
    app.detail = None;
    app.status = if errors.is_empty() {
        format!("{} ranked results from {} discovery queries", app.results.len(), queries.len())
    } else {
        format!("{} results; {} search errors", app.results.len(), errors.len())
    };
}

fn discovery_queries(input: &str) -> Vec<String> {
    let normalized = input.trim().to_lowercase();
    let mut queries = vec![normalized.clone()];

    let aliases: &[(&[&str], &[&str])] = &[
        (&["tui", "terminal ui", "terminal user interface", "text user interface"], &["ratatui", "crossterm", "termion", "tui", "terminal interface"]),
        (&["http", "http client", "web request", "rest client"], &["reqwest", "ureq", "hyper", "http client"]),
        (&["cli", "command line", "args", "argument parser"], &["clap", "argh", "bpaf", "command line parser"]),
        (&["serialize", "serialization", "json", "deserialize"], &["serde", "serde_json", "serialization"]),
        (&["async", "async runtime", "runtime"], &["tokio", "async-std", "smol", "async runtime"]),
        (&["database", "sqlite", "sql"], &["sqlx", "rusqlite", "diesel", "sqlite"]),
        (&["error", "errors", "error handling"], &["anyhow", "thiserror", "eyre", "error handling"]),
    ];

    for (triggers, expansions) in aliases {
        if triggers.iter().any(|trigger| normalized.contains(trigger)) {
            queries.extend(expansions.iter().map(|s| s.to_string()));
        }
    }

    if normalized.contains(' ') {
        queries.extend(normalized.split_whitespace().map(str::to_string));
    }

    queries.dedup();
    queries.truncate(8);
    queries
}

fn score_crate(original: &str, query: &str, query_index: usize, rank: usize, krate: &CrateSummary) -> u64 {
    let mut score = 1_000u64.saturating_sub((query_index as u64) * 75).saturating_sub((rank as u64) * 20);
    let haystack = format!("{} {}", krate.name.to_lowercase(), krate.description.clone().unwrap_or_default().to_lowercase());
    for word in original.to_lowercase().split_whitespace() {
        if haystack.contains(word) { score += 150; }
    }
    if krate.name.eq_ignore_ascii_case(query) { score += 2_000; }
    if krate.name.to_lowercase().contains(query) { score += 500; }
    if krate.documentation.is_some() { score += 100; }
    score + krate.downloads.min(5_000_000) / 10_000
}

async fn view_selected_docs(app: &mut App) {
    if app.results.is_empty() {
        app.status = "Search first, then select a crate to open docs".into();
        return;
    }

    let Some(krate) = app.results.get(app.selected).cloned() else { return; };

    if let Some(path) = find_project_doc_file(&krate) {
        load_doc_file(app, &krate.name, &path, "Loaded current project docs");
        return;
    }

    if crate_is_in_current_project(&krate.name) {
        start_doc_generation_job(app, krate, true);
        return;
    }

    if let Some(path) = find_cached_doc_file(&krate) {
        load_doc_file(app, &krate.name, &path, "Loaded Rustle cached docs");
        return;
    }

    start_doc_generation_job(app, krate, false);
}

fn load_doc_file(app: &mut App, crate_name: &str, path: &Path, status: &str) {
    match fs::read_to_string(path) {
        Ok(html) => {
            let text = html2text::from_read(html.as_bytes(), 100).unwrap_or_else(|_| "Could not render docs HTML".into());
            load_doc_text(app, crate_name, &text, status);
        }
        Err(e) => app.status = e.to_string(),
    }
}

fn load_doc_text(app: &mut App, crate_name: &str, text: &str, status: &str) {
    app.doc_title = format!("{} docs", crate_name);
    app.doc_text = clean_doc_text(text);
    app.doc_scroll = 0;
    app.doc_find_active = false;
    app.doc_find_query.clear();
    app.doc_matches.clear();
    app.doc_match_index = 0;
    app.mode = Mode::DocView;
    app.status = format!("{status}. Esc returns to results.");
}

fn show_error_doc(app: &mut App, title: &str, error: &str) {
    app.doc_title = title.into();
    app.doc_text = error.into();
    app.doc_scroll = 0;
    app.doc_find_active = false;
    app.doc_find_query.clear();
    app.doc_matches.clear();
    app.doc_match_index = 0;
    app.mode = Mode::DocView;
    app.status = "Full error shown in main pane. Esc returns to results.".into();
}

fn clean_doc_text(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.eq_ignore_ascii_case("settings") && !trimmed.eq_ignore_ascii_case("help")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn start_doc_find(app: &mut App) {
    app.doc_find_active = true;
    app.doc_find_query.clear();
    app.doc_matches.clear();
    app.doc_match_index = 0;
    app.status = "Find in docs: type query, Enter to keep, Esc to cancel".into();
}

fn finish_doc_find(app: &mut App) {
    app.doc_find_active = false;
    update_doc_matches(app);
    jump_to_doc_match(app);
}

fn update_doc_matches(app: &mut App) {
    app.doc_matches.clear();
    app.doc_match_index = 0;
    let query = app.doc_find_query.trim().to_lowercase();
    if query.is_empty() { return; }

    app.doc_matches = app.doc_text
        .lines()
        .enumerate()
        .filter_map(|(line_no, line)| line.to_lowercase().contains(&query).then_some(line_no))
        .collect();

    jump_to_doc_match(app);
}

fn next_doc_match(app: &mut App) {
    if app.doc_matches.is_empty() { return; }
    app.doc_match_index = (app.doc_match_index + 1) % app.doc_matches.len();
    jump_to_doc_match(app);
}

fn prev_doc_match(app: &mut App) {
    if app.doc_matches.is_empty() { return; }
    app.doc_match_index = if app.doc_match_index == 0 { app.doc_matches.len() - 1 } else { app.doc_match_index - 1 };
    jump_to_doc_match(app);
}

fn jump_to_doc_match(app: &mut App) {
    if let Some(line_no) = app.doc_matches.get(app.doc_match_index) {
        app.doc_scroll = (*line_no).saturating_sub(2) as u16;
        app.status = format!("Match {} of {} at line {}", app.doc_match_index + 1, app.doc_matches.len(), line_no + 1);
    } else if !app.doc_find_query.trim().is_empty() {
        app.status = format!("No matches for '{}'", app.doc_find_query);
    }
}

async fn fetch_detail(app: &mut App) {
    let Some(name) = app.results.get(app.selected).map(|c| c.name.clone()) else { return; };
    let url = format!("https://crates.io/api/v1/crates/{name}");
    match reqwest::Client::new().get(url).header("User-Agent", "rustle/0.1").send().await {
        Ok(resp) => match resp.json::<CrateResponse>().await { Ok(body) => { app.detail = Some(body.krate); app.status = "Loaded crate details".into(); }, Err(e) => app.status = e.to_string() },
        Err(e) => app.status = e.to_string(),
    }
}

fn crate_text(c: &CrateSummary) -> String {
    format!("{} v{}\n\n{}\n\nScore: {}\nMatched by: {}\nDownloads: {}\nDocs: {}\nRepo: {}\nHomepage: {}", c.name, c.max_version, c.description.clone().unwrap_or_default(), c.score, c.matched_by.join(", "), c.downloads, c.documentation.clone().unwrap_or_default(), c.repository.clone().unwrap_or_default(), c.homepage.clone().unwrap_or_default())
}

fn crate_doc_dir_name(crate_name: &str) -> String {
    crate_name.replace('-', "_")
}

fn find_project_doc_file(krate: &CrateSummary) -> Option<PathBuf> {
    let doc_dir = crate_doc_dir_name(&krate.name);
    let target_dir = current_project_target_dir()?;
    find_doc_index_in_target_dir(&target_dir, &doc_dir)
}

fn find_doc_index_in_target_dir(target_dir: &Path, doc_dir: &str) -> Option<PathBuf> {
    let direct = target_dir.join("doc").join(doc_dir).join("index.html");
    if direct.exists() { return Some(direct); }

    // Cross-compiled projects often place docs under target/<triple>/doc/.
    let entries = fs::read_dir(target_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path().join("doc").join(doc_dir).join("index.html");
        if path.exists() { return Some(path); }
    }
    None
}

fn current_project_target_dir() -> Option<PathBuf> {
    cargo_metadata::MetadataCommand::new()
        .exec()
        .ok()
        .map(|metadata| metadata.target_directory.into_std_path_buf())
}

fn find_cached_doc_file(krate: &CrateSummary) -> Option<PathBuf> {
    let doc_dir = crate_doc_dir_name(&krate.name);
    let cache = rustle_cache_dir()?;
    let path = cache.join("docs").join(&krate.name).join(&krate.max_version).join("target/doc").join(&doc_dir).join("index.html");
    path.exists().then_some(path)
}

fn rustle_cache_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "rustle", "rustle").map(|dirs| dirs.cache_dir().to_path_buf())
}

fn crate_is_in_current_project(crate_name: &str) -> bool {
    let Ok(metadata) = cargo_metadata::MetadataCommand::new().exec() else { return false; };
    let Some(root) = metadata.root_package() else { return false; };

    root.dependencies.iter().any(|dep| {
        dep.name == crate_name
            || dep.name.replace('-', "_") == crate_name.replace('-', "_")
            || dep.rename.as_deref() == Some(crate_name)
    })
}

fn start_doc_generation_job(app: &mut App, krate: CrateSummary, current_project: bool) {
    let (tx, rx) = mpsc::unbounded_channel();
    let crate_name = krate.name.clone();
    app.status = format!("Generating docs for {crate_name}...");
    app.doc_job = Some(DocJob { crate_name: crate_name.clone(), spinner_tick: 0, latest_line: "starting cargo doc".into(), rx });

    tokio::spawn(async move {
        let result = if current_project {
            generate_current_project_docs_streaming(&krate, tx.clone()).await
        } else {
            generate_cached_docs_streaming(&krate, tx.clone()).await
        };
        let status = if current_project { "Generated and loaded current project docs" } else { "Generated and loaded local cached docs" }.to_string();
        let _ = tx.send(JobEvent::Done { crate_name, path: result.map_err(|e| e.to_string()), status });
    });
}

async fn run_cargo_doc_streaming(project_dir: &Path, tx: mpsc::UnboundedSender<JobEvent>) -> Result<()> {
    let mut child = Command::new("cargo")
        .arg("doc")
        .current_dir(project_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(stderr) = child.stderr.take() {
        let tx_stderr = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx_stderr.send(JobEvent::Line(line.trim().to_string()));
            }
        });
    }

    if let Some(stdout) = child.stdout.take() {
        let tx_stdout = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx_stdout.send(JobEvent::Line(line.trim().to_string()));
            }
        });
    }

    let status = child.wait().await?;
    if status.success() { Ok(()) } else { Err(anyhow::anyhow!("cargo doc exited with {status}")) }
}

async fn generate_current_project_docs_streaming(krate: &CrateSummary, tx: mpsc::UnboundedSender<JobEvent>) -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    let target_dir = current_project_target_dir().unwrap_or_else(|| cwd.join("target"));
    let doc_dir = crate_doc_dir_name(&krate.name);
    if let Some(path) = find_doc_index_in_target_dir(&target_dir, &doc_dir) { return Ok(path); }
    run_cargo_doc_streaming(&cwd, tx).await?;
    if let Some(path) = find_doc_index_in_target_dir(&target_dir, &doc_dir) {
        Ok(path)
    } else {
        Err(anyhow::anyhow!("cargo doc finished, but no {doc_dir}/index.html was found under {} or its target-triple doc directories", target_dir.display()))
    }
}

async fn generate_cached_docs_streaming(krate: &CrateSummary, tx: mpsc::UnboundedSender<JobEvent>) -> Result<PathBuf> {
    let cache = rustle_cache_dir().ok_or_else(|| anyhow::anyhow!("could not find cache directory"))?;
    let project_dir = cache.join("docs").join(&krate.name).join(&krate.max_version);
    let doc_file = project_dir.join("target/doc").join(crate_doc_dir_name(&krate.name)).join("index.html");
    if doc_file.exists() { return Ok(doc_file); }

    fs::create_dir_all(&project_dir)?;
    if !project_dir.join("Cargo.toml").exists() {
        let cargo_toml = format!(
            "[package]\nname = \"rustle-docs-{}\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\n{} = \"={}\"\n",
            krate.name.replace('_', "-").replace('.', "-"),
            krate.name,
            krate.max_version,
        );
        fs::write(project_dir.join("Cargo.toml"), cargo_toml)?;
        fs::create_dir_all(project_dir.join("src"))?;
        fs::write(project_dir.join("src/lib.rs"), "// rustle scratch project for local docs\n")?;
    }

    run_cargo_doc_streaming(&project_dir, tx).await?;

    if doc_file.exists() { Ok(doc_file) } else { Err(anyhow::anyhow!("cargo doc finished but {} was not created", doc_file.display())) }
}

fn find_local_docs() -> Vec<PathBuf> {
    let mut docs = vec![];
    if let Ok(cwd) = std::env::current_dir() {
        let target_doc = cwd.join("target/doc/index.html");
        if target_doc.exists() { docs.push(target_doc); }
    }
    if let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()) {
        let rustup = home.join(".rustup/toolchains");
        if let Ok(toolchains) = fs::read_dir(rustup) {
            for t in toolchains.flatten() {
                let p = t.path().join("share/doc/rust/html/index.html");
                if p.exists() { docs.push(p); }
            }
        }
    }
    docs
}

fn open_local_doc(app: &mut App) {
    if let Some(path) = app.local_docs.get(app.selected) {
        match fs::read_to_string(path) {
            Ok(html) => app.status = html2text::from_read(html.as_bytes(), 100).unwrap_or_else(|_| "Could not render html".into()).lines().take(1).collect::<Vec<_>>().join(" "),
            Err(e) => app.status = e.to_string(),
        }
    }
}

fn current_len(app: &App) -> usize {
    match app.mode {
        Mode::Crates => app.results.len(),
        Mode::LocalDocs => app.local_docs.len(),
        Mode::DocView => 0,
    }
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    Ok(Terminal::new(CrosstermBackend::new(stdout))?)
}

fn restore_terminal() -> Result<()> {
    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen)?;
    Ok(())
}
