//! Rendering. The transcript is a scrolling view over `App::rows`.

use crate::tui::layout::{design_bands, design_composer_rows, footer, sized_popup};
use crate::tui::motion;
use crate::tui::palette::Palette;
use crate::tui::state::{App, ModeKind, Row};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};
use std::fmt::Write;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn draw(frame: &mut Frame, app: &mut App) {
    draw_with(frame, app, None)
}

/// Draws with everything the status bar needs.
///
/// The runtime is optional so the view can be rendered in a test with no store
/// behind it; without it the undo hint is simply absent, which is a less
/// informative status line rather than a wrong one.
pub fn draw_with(frame: &mut Frame, app: &mut App, runtime: Option<&crate::runtime::UiRuntime>) {
    let area = frame.size();
    let palette = Palette::of(app.theme);
    frame.render_widget(Block::default().style(palette.base()), area);
    let selecting = app.mode() == ModeKind::Picking;
    let bands = design_bands(area, design_composer_rows(area.height), selecting);
    draw_redesign_header(frame, bands.header, app, runtime, &palette);

    if area.width < 30 || area.height < 14 {
        frame.render_widget(
            Paragraph::new("Resize to at least 30 × 14 to use Zij")
                .style(Style::default().fg(palette.muted).bg(palette.bg)),
            bands.body,
        );
    } else if app.mode() == ModeKind::Home {
        draw_home(frame, bands.body, app, runtime, &palette);
    } else {
        let panel_mode = matches!(
            app.mode(),
            ModeKind::Sessions
                | ModeKind::Jobs
                | ModeKind::Skills
                | ModeKind::Files
                | ModeKind::Plan
                | ModeKind::Checkpoints
        );
        let split_panel = panel_mode && bands.content.width >= 90;
        if let Some(inspector) = bands.inspector {
            draw_transcript(frame, bands.transcript, app, &palette);
            draw_selection_inspector(frame, inspector, app, &palette);
        } else if split_panel {
            let panel_width = if split_panel { 38 } else { 32 };
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(48), Constraint::Length(panel_width)])
                .split(bands.content);
            draw_transcript(frame, columns[0], app, &palette);
            draw_navigation_panel(frame, columns[1], app, &palette);
        } else {
            draw_transcript(frame, bands.content, app, &palette);
            if panel_mode {
                let panel =
                    sized_popup(bands.content, bands.content.height.saturating_sub(2), 8, 30);
                frame.render_widget(Clear, panel);
                draw_navigation_panel(frame, panel, app, &palette);
            }
        }
    }
    draw_redesign_composer(frame, bands.composer, app, runtime, &palette);
    draw_redesign_footer(frame, bands.footer, app, &palette);

    // Modes that replace the shared work surface are drawn last. Sessions, jobs,
    // and skills are handled above as navigation panels, leaving the transcript
    // visible beside them.
    let whole = if app.mode().is_full_screen() { area } else { bands.body };
    match app.mode() {
        ModeKind::Jobs
        | ModeKind::Skills
        | ModeKind::Sessions
        | ModeKind::Files
        | ModeKind::Plan
        | ModeKind::Checkpoints => {}
        // Full screen, and `Clear`ed inside: a half-covered transcript behind a
        // log invites the reader to think the log ends where the panel does.
        ModeKind::Output => draw_output(frame, whole, app, &palette),
        ModeKind::Diff => draw_diff(frame, whole, app, &palette),
        ModeKind::Review => draw_review(frame, whole, app, &palette),
        ModeKind::Reader => draw_reader(frame, whole, app, &palette),
        ModeKind::Help => draw_help(frame, whole, &palette),
        ModeKind::Palette => draw_command_palette(frame, whole, app, &palette),
        ModeKind::Settings => draw_settings(frame, whole, app, runtime, &palette),
        ModeKind::Prompts => draw_prompts(frame, whole, app, &palette),
        ModeKind::ProviderSetup => draw_provider_setup(frame, whole, app, runtime, &palette),
        ModeKind::ConfigRecovery => draw_config_recovery(frame, whole, app, &palette),
        ModeKind::Menu => {
            if let Some(menu) = app.menu() {
                draw_message_menu(frame, whole, app, menu, &palette);
            }
        }
        ModeKind::Confirm => {
            if let Some(confirm) = app.confirm() {
                draw_confirm(frame, whole, confirm, &palette);
            }
        }
        ModeKind::Home | ModeKind::Transcript | ModeKind::Picking => {}
    }

    // Above every mode, in this order. These are the only two things that can be
    // open at once, and they are what the turn waits *for*: an overlay over either
    // is a hang with no cause on screen. The question is on top because the key
    // handler reads it first: a question is the model asking, a permission is a
    // decision already asked for, so answering the permission strands the question.
    if let Some(ask) = &app.ask {
        draw_permission(frame, area, app, ask, &palette);
    }
    if let Some(question) = &app.question {
        draw_question(frame, area, question, &palette);
    }
}

fn draw_redesign_header(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    runtime: Option<&crate::runtime::UiRuntime>,
    palette: &Palette,
) {
    frame.render_widget(Block::default().style(Style::default().bg(palette.bar)), area);
    let workspace = runtime.map(|runtime| workspace_label(&runtime.cwd)).unwrap_or_else(|| {
        std::env::current_dir().map_or_else(|_| "workspace".into(), |path| workspace_label(&path))
    });
    let workspace = safe_terminal_text(&workspace);
    let branch = runtime
        .and_then(|runtime| git_branch(&runtime.cwd))
        .map(|branch| safe_terminal_text(&branch));
    let mut spans = vec![
        Span::styled(" zij_ ", Style::default().fg(palette.aqua).add_modifier(Modifier::BOLD)),
        Span::styled("│ ", Style::default().fg(palette.rail)),
        Span::styled(workspace, Style::default().fg(palette.strong).add_modifier(Modifier::BOLD)),
    ];
    if let Some(branch) = branch {
        spans.push(Span::styled("  git:", Style::default().fg(palette.muted)));
        spans.push(Span::styled(branch, Style::default().fg(palette.aqua)));
    }
    if let Some(title) = app
        .session_id
        .as_deref()
        .and_then(|id| app.sessions.iter().find(|session| session.id == id))
        .and_then(|session| session.title.as_deref())
        && !title.is_empty()
    {
        spans.push(Span::styled("  /  ", Style::default().fg(palette.rail)));
        spans.push(Span::styled(
            safe_terminal_text(title),
            Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
        ));
    }
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let controls = format!("{version}   F2 {}   F1 Help", app.theme.label());
    let used = spans
        .iter()
        .map(|span| unicode_width::UnicodeWidthStr::width(span.content.as_ref()))
        .sum::<usize>();
    let controls_width = unicode_width::UnicodeWidthStr::width(controls.as_str());
    let gap = (area.width as usize).saturating_sub(used + controls_width + 1);
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(version, Style::default().fg(palette.muted)));
    spans.push(Span::raw("   "));
    spans
        .push(Span::styled("F2", Style::default().fg(palette.accent).add_modifier(Modifier::BOLD)));
    spans.push(Span::styled(
        format!(" {}   ", app.theme.label()),
        Style::default().fg(palette.text),
    ));
    spans
        .push(Span::styled("F1", Style::default().fg(palette.accent).add_modifier(Modifier::BOLD)));
    spans.push(Span::styled(" Help", Style::default().fg(palette.text)));
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(palette.bar)),
        area,
    );
}

fn workspace_label(path: &std::path::Path) -> String {
    let display = path.to_string_lossy().replace('\\', "/");
    if display.chars().count() <= 34 {
        return display;
    }
    let parts: Vec<&str> = display.split('/').filter(|part| !part.is_empty()).collect();
    match parts.as_slice() {
        [] => display,
        [last] => format!("…/{last}"),
        _ => format!("…/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]),
    }
}

fn git_branch(workspace: &std::path::Path) -> Option<String> {
    let dot_git = workspace.join(".git");
    let head = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else {
        let pointer = std::fs::read_to_string(dot_git).ok()?;
        let target = pointer.trim().strip_prefix("gitdir:")?.trim();
        let target = std::path::PathBuf::from(target);
        let target = if target.is_absolute() { target } else { workspace.join(target) };
        target.join("HEAD")
    };
    let value = std::fs::read_to_string(head).ok()?;
    let branch = value.trim().strip_prefix("ref: refs/heads/")?;
    (!branch.is_empty()).then(|| branch.to_owned())
}

fn draw_home(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    _runtime: Option<&crate::runtime::UiRuntime>,
    palette: &Palette,
) {
    if area.is_empty() {
        return;
    }
    let recent_count = if area.height >= 24 {
        3
    } else if area.height >= 17 {
        2
    } else {
        1
    };
    let visible = app.sessions.len().min(recent_count);
    let first = app.session_index.saturating_sub(visible.saturating_sub(1));
    let list_rows = visible as u16 + u16::from(!app.sessions.is_empty());
    let art_height = area.height.saturating_sub(list_rows + 2);
    let wide = area.width >= 75 && art_height >= 10;
    let stacked = !wide && area.width >= 34 && art_height >= 18;
    let wordmark_width = if wide { 30 } else { 0 };
    let mark_rows = if stacked { 8 } else { 0 };
    let wave_height = art_height.saturating_sub(mark_rows);
    let wave_width = (area.width as usize).saturating_sub(wordmark_width + usize::from(wide) * 4);
    if let Some(wave) = crate::tui::art::wave(app.theme, wave_width, wave_height as usize) {
        let wave_cols = wave
            .iter()
            .map(|line| line.spans.iter().map(|span| span.content.width()).sum::<usize>())
            .max()
            .unwrap_or(0)
            .min(area.width as usize);
        let x = if wide {
            area.x + wordmark_width as u16 + 4
        } else {
            area.x + (area.width.saturating_sub(wave_cols as u16) / 2)
        };
        let art_y = area.y + mark_rows;
        let y = art_y + wave_height.saturating_sub(wave.len() as u16) / 2;
        let wave_area = Rect { x, y, width: area.x + area.width - x, height: wave.len() as u16 };
        frame.render_widget(Paragraph::new(wave).style(Style::default().bg(palette.bg)), wave_area);
        if wide {
            let mark = crate::tui::art::wordmark(app.theme);
            let mark_area = Rect {
                x: area.x,
                y: y + wave_area.height.saturating_sub(7) / 2,
                width: wordmark_width as u16,
                height: 7.min(area.height),
            };
            frame.render_widget(Paragraph::new(mark), mark_area);
            if mark_area.y + mark_area.height < area.y + area.height {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            "Zij Agent",
                            Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("  v{}", env!("CARGO_PKG_VERSION")),
                            Style::default().fg(palette.muted),
                        ),
                    ])),
                    Rect {
                        x: mark_area.x,
                        y: mark_area.y + mark_area.height,
                        width: mark_area.width,
                        height: 1,
                    },
                );
            }
        } else if stacked {
            let mark = crate::tui::art::wordmark(app.theme);
            let mark_area = Rect {
                x: area.x + area.width.saturating_sub(30) / 2,
                y: area.y,
                width: 30.min(area.width),
                height: 7,
            };
            frame.render_widget(Paragraph::new(mark), mark_area);
        } else {
            let line = Line::from(vec![
                Span::styled(
                    "zij",
                    Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
                ),
                Span::styled("_", Style::default().fg(palette.aqua).add_modifier(Modifier::BOLD)),
            ]);
            frame.render_widget(
                Paragraph::new(line),
                Rect {
                    x: area.x + area.width.saturating_sub(5) / 2,
                    y: area.y,
                    width: 5.min(area.width),
                    height: 1,
                },
            );
        }
    } else {
        let y = area.y + art_height / 2;
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "zij",
                    Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
                ),
                Span::styled("_", Style::default().fg(palette.aqua).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("  v{}", env!("CARGO_PKG_VERSION")),
                    Style::default().fg(palette.muted),
                ),
            ])),
            Rect { x: area.x, y, width: area.width, height: 1 },
        );
    }

    let heading_y = area.y + area.height.saturating_sub(list_rows.max(1));
    if app.sessions.is_empty() {
        frame.render_widget(
            Paragraph::new("No recent sessions · start a prompt below")
                .style(Style::default().fg(palette.muted)),
            Rect { x: area.x, y: heading_y, width: area.width, height: 1 },
        );
        return;
    }
    let heading = Line::from(vec![
        Span::styled(
            "Recent sessions",
            Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ─────────────────────────────  ", Style::default().fg(palette.rail)),
        Span::styled("Tab", Style::default().fg(palette.accent).add_modifier(Modifier::BOLD)),
        Span::styled(" All sessions", Style::default().fg(palette.muted)),
    ]);
    frame.render_widget(
        Paragraph::new(heading),
        Rect { x: area.x, y: heading_y, width: area.width, height: 1 },
    );
    for (offset, session) in app.sessions.iter().skip(first).take(visible).enumerate() {
        let y = heading_y + 1 + offset as u16;
        let selected = first + offset == app.session_index;
        let title = session
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or("Untitled session");
        let title = safe_terminal_text(title);
        let age = relative_age(session.updated_at);
        let marker = if selected { "› " } else { "  " };
        let width = area.width as usize;
        let age_width = age.width().min(width);
        let title_limit = width.saturating_sub(age_width + 3);
        let title = truncate(&title, title_limit);
        let title_width = title.width();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(marker, Style::default().fg(palette.accent)),
                Span::styled(
                    title,
                    Style::default()
                        .fg(if selected { palette.accent } else { palette.text })
                        .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                ),
                Span::raw(" ".repeat(width.saturating_sub(age_width + title_width + 2))),
                Span::styled(age, Style::default().fg(palette.muted)),
            ])),
            Rect { x: area.x, y, width: area.width, height: 1 },
        );
    }
}

fn relative_age(timestamp: i64) -> String {
    let seconds = if timestamp > 10_000_000_000 { timestamp / 1000 } else { timestamp };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64);
    let age = now.saturating_sub(seconds).max(0) as u64;
    if age < 60 {
        "now".into()
    } else if age < 3600 {
        format!("{}m ago", age / 60)
    } else if age < 86_400 {
        format!("{}h ago", age / 3600)
    } else if age < 2_592_000 {
        format!("{}d ago", age / 86_400)
    } else {
        format!("{}w ago", age / 604_800)
    }
}

fn draw_redesign_composer(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    runtime: Option<&crate::runtime::UiRuntime>,
    palette: &Palette,
) {
    if area.is_empty() {
        return;
    }
    let focused = matches!(app.mode(), ModeKind::Home | ModeKind::Transcript);
    let surface = if focused { palette.input } else { palette.popup };
    frame.render_widget(Block::default().style(Style::default().bg(surface)), area);
    let rail = if focused { palette.accent } else { palette.rail };
    for y in area.y..area.y + area.height {
        frame.buffer_mut().get_mut(area.x, y).set_symbol("▌").set_fg(rail).set_bg(surface);
    }
    let text_x = area.x + 3;
    let text_width = area.width.saturating_sub(5);
    let placeholder = if text_width < 36 && app.mode() == ModeKind::Home {
        "Ask Zij…"
    } else if app.mode() == ModeKind::Home {
        "Ask Zij to build, fix, or explain something…"
    } else if app.mode() == ModeKind::Picking {
        "Write a follow-up…"
    } else {
        "Ask a follow-up…"
    };
    let content_height = if area.height >= 3 { area.height - 1 } else { area.height };
    let selection = app.composer_selection();
    let lines = if app.composer.is_empty() {
        vec![Line::from(Span::styled(placeholder, Style::default().fg(palette.muted)))]
    } else {
        composer_lines(&app.composer, selection, palette, text_width as usize)
    };
    let (cursor_row, cursor_column) =
        composer_visual_cursor(&app.composer, app.composer_cursor, text_width as usize);
    let start_row = cursor_row.saturating_sub(content_height.saturating_sub(1) as usize);
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((start_row.min(u16::MAX as usize) as u16, 0))
            .style(Style::default().fg(palette.text).bg(surface)),
        Rect { x: text_x, y: area.y, width: text_width, height: content_height },
    );
    if area.height >= 3 {
        let agent = app
            .session_id
            .as_deref()
            .and_then(|id| app.sessions.iter().find(|session| session.id == id))
            .and_then(|session| session.agent_id.as_deref())
            .unwrap_or("Build");
        let model = app
            .session_id
            .as_deref()
            .and_then(|id| app.sessions.iter().find(|session| session.id == id))
            .and_then(|session| session.model_ref.as_deref())
            .map(str::to_owned)
            .or_else(|| app.configured_model.clone())
            .unwrap_or_else(|| "configured model".to_owned());
        let info =
            if area.width >= 42 { format!("{agent}  ·  {model}") } else { agent.to_owned() };
        let info_width = info.width();
        let right = if focused {
            if app.composer.is_empty() { "/ Commands" } else { "Enter Send" }
        } else {
            "Esc Compose"
        };
        let right_width = right.width().min(area.width as usize);
        let y = area.y + area.height - 1;
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(info, Style::default().fg(palette.aqua).add_modifier(Modifier::BOLD)),
                Span::styled("  ·  ", Style::default().fg(palette.rail)),
                Span::styled("@ Files", Style::default().fg(palette.text)),
                Span::raw(" ".repeat(
                    (area.width as usize).saturating_sub(right_width + 3 + info_width + 7),
                )),
                Span::styled(right, Style::default().fg(palette.accent)),
            ]))
            .style(Style::default().bg(surface)),
            Rect { x: area.x + 2, y, width: area.width.saturating_sub(2), height: 1 },
        );
    }
    if focused && app.composer_cursor <= app.composer.len() && area.height >= 2 {
        let y = area.y
            + cursor_row.saturating_sub(start_row).min(content_height.saturating_sub(1) as usize)
                as u16;
        let x = text_x + cursor_column.min(text_width.saturating_sub(1) as usize) as u16;
        if x < area.x + area.width && y < area.y + content_height {
            frame.set_cursor(x, y);
        }
    }
    let _ = runtime;
}

fn composer_visual_cursor(text: &str, cursor: usize, width: usize) -> (usize, usize) {
    use unicode_segmentation::UnicodeSegmentation;
    let width = width.max(1);
    let mut row = 0usize;
    let mut column = 0usize;
    for (index, grapheme) in text.grapheme_indices(true) {
        if index >= cursor {
            break;
        }
        if grapheme == "\n" {
            row += 1;
            column = 0;
            continue;
        }
        let grapheme_width = grapheme.width().min(width);
        if column > 0 && column + grapheme_width > width {
            row += 1;
            column = 0;
        }
        column += grapheme_width;
    }
    if column >= width { (row + 1, 0) } else { (row, column) }
}

fn composer_lines(
    text: &str,
    selection: Option<(usize, usize)>,
    palette: &Palette,
    width: usize,
) -> Vec<Line<'static>> {
    use unicode_segmentation::UnicodeSegmentation;
    let width = width.max(1);
    let mut lines = Vec::new();
    let (selection_start, selection_end) = selection.unwrap_or((0, 0));
    let mut spans = Vec::new();
    let mut segment = String::new();
    let mut segment_selected = false;
    let mut has_segment = false;
    let mut column = 0usize;
    for (index, grapheme) in text.grapheme_indices(true) {
        let grapheme_end = index + grapheme.len();
        if grapheme == "\n" {
            flush_composer_segment(
                &mut spans,
                &mut segment,
                segment_selected,
                has_segment,
                palette,
            );
            lines.push(Line::from(std::mem::take(&mut spans)));
            has_segment = false;
            column = 0;
            continue;
        }
        let grapheme_width = grapheme.width().min(width);
        if column > 0 && column + grapheme_width > width {
            flush_composer_segment(
                &mut spans,
                &mut segment,
                segment_selected,
                has_segment,
                palette,
            );
            lines.push(Line::from(std::mem::take(&mut spans)));
            has_segment = false;
            column = 0;
        }
        let selected = index < selection_end && grapheme_end > selection_start;
        if has_segment && selected != segment_selected {
            flush_composer_segment(&mut spans, &mut segment, segment_selected, true, palette);
        }
        segment_selected = selected;
        has_segment = true;
        segment.push_str(&safe_terminal_text(grapheme));
        column += grapheme_width;
    }
    flush_composer_segment(&mut spans, &mut segment, segment_selected, has_segment, palette);
    lines.push(Line::from(spans));
    lines
}

fn flush_composer_segment(
    spans: &mut Vec<Span<'static>>,
    segment: &mut String,
    selected: bool,
    has_segment: bool,
    palette: &Palette,
) {
    if !has_segment {
        return;
    }
    let text = std::mem::take(segment);
    spans.push(if selected {
        Span::styled(text, Style::default().bg(palette.picked).fg(palette.strong))
    } else {
        Span::raw(text)
    });
}

fn draw_redesign_footer(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    if area.is_empty() {
        return;
    }
    frame.render_widget(Block::default().style(Style::default().bg(palette.bar)), area);
    let mut hints = if app.history_search_active {
        format!("Find: {}▏   Enter Done   Esc Cancel", safe_terminal_text(&app.history_search))
    } else if app.mode() == ModeKind::Home {
        if app.composer.is_empty() {
            if area.width < 52 {
                "↑↓ Sessions · Enter Resume · Ctrl+C Quit".to_owned()
            } else {
                "Enter Resume   ↑↓ Select   / Commands   Tab Sessions   Ctrl+N New".to_owned()
            }
        } else {
            if area.width < 52 {
                "Enter Send · Shift+Enter Newline · Ctrl+C Quit".to_owned()
            } else {
                "Enter Send   Shift+Enter Newline   @ Files   Tab Sessions   Ctrl+C Quit".to_owned()
            }
        }
    } else if app.mode() == ModeKind::Picking {
        if area.width < 52 {
            "↑↓ Move · Enter Actions · Esc Type · f Find".to_owned()
        } else {
            "↑↓ Move   Enter Actions   Esc Type   Space Inspect   f Find   Tab Sessions".to_owned()
        }
    } else if app.running() {
        if area.width < 52 {
            "Enter Queue · Esc Stop · Ctrl+C Quit".to_owned()
        } else {
            "Enter Queue   Esc Interrupt   Shift+Enter Newline   @ Files   Ctrl+C Quit".to_owned()
        }
    } else {
        if area.width < 52 {
            "Enter Send · Esc Select · Ctrl+C Quit".to_owned()
        } else {
            "Enter Send   Esc Select   Shift+Enter Newline   @ Files   Tab Sessions   Ctrl+C Quit"
                .to_owned()
        }
    };
    if app.undo_available() {
        hints = format!("/undo available   {hints}");
    }
    let available = area.width as usize;
    let status = safe_terminal_text(&app.status);
    if status.is_empty() {
        frame.render_widget(
            Paragraph::new(hints).style(Style::default().fg(palette.muted).bg(palette.bar)),
            area,
        );
        return;
    }
    let status_budget = (available / 3).clamp(8, 32).min(available);
    let status = truncate(&status, status_budget);
    let status_width = status.width().min(available);
    let hint_width = available.saturating_sub(status_width + 3);
    let hints = truncate(&hints, hint_width);
    let color = if app.status_is_notice { palette.warn } else { palette.muted };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(status, Style::default().fg(color)),
            Span::styled(" · ", Style::default().fg(palette.rail)),
            Span::styled(hints, Style::default().fg(palette.muted)),
        ]))
        .style(Style::default().bg(palette.bar)),
        area,
    );
}

fn draw_selection_inspector(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    if area.is_empty() {
        return;
    }
    let selected = app.pick_at().and_then(|index| app.rows.get(index));
    let Some(row) = selected else { return };
    let (title, status, details) = match row {
        Row::User { text, .. } => ("User message", "", text.as_str()),
        Row::Assistant { text, .. } => ("Zij response", "", text.as_str()),
        Row::Reasoning { text, expanded, .. } => {
            ("Reasoning", if *expanded { "expanded" } else { "collapsed" }, text.as_str())
        }
        Row::Tool { name, status, detail, diff, diff_path, .. } => (
            name.as_str(),
            status.as_str(),
            diff.as_deref().unwrap_or_else(|| {
                if detail.is_empty() { diff_path.as_deref().unwrap_or("") } else { detail.as_str() }
            }),
        ),
        Row::Step { text, .. } => ("Usage", "", text.as_str()),
        Row::Notice { text } => ("Notice", "", text.as_str()),
    };
    let lines = vec![
        Line::from(vec![
            Span::styled(
                "Selection",
                Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ".repeat(area.width.saturating_sub(13) as usize)),
            Span::styled(
                format!("{} / {}", app.pick_at().unwrap_or(0) + 1, app.rows.len()),
                Style::default().fg(palette.accent),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            safe_terminal_text(title),
            Style::default().fg(palette.lilac).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            status,
            Style::default().fg(if status == "failed" || status == "error" {
                palette.danger
            } else {
                palette.ok
            }),
        )),
        Line::from(""),
    ];
    let mut lines = lines;
    lines.extend(safe_terminal_text(details).lines().map(|line| Line::from(line.to_owned())));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Actions",
        Style::default().fg(palette.strong).add_modifier(Modifier::BOLD),
    )));
    lines.extend(app.selected_actions().into_iter().map(|action| {
        let (label, _, shortcut) = action.entry();
        Line::from(vec![
            Span::styled(
                shortcut.map_or_else(|| "   ".to_owned(), |key| format!("{key}  ")),
                Style::default().fg(palette.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(label, Style::default().fg(palette.text)),
        ])
    }));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(palette.text).bg(palette.bg)),
        area,
    );
}

fn draw_reader(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let Some((title, body)) = app.reader_content() else { return };
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(format!(" {} · recorded history ", safe_terminal_text(&title)));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let text = safe_terminal_text(&body);
    let lines = text.lines().map(|line| Line::from(line.to_owned())).collect::<Vec<_>>();
    let max_scroll =
        wrapped_height(&lines, inner.width as usize).saturating_sub(inner.height as usize);
    let scroll = app.reader_scroll_offset().min(max_scroll);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .scroll((scroll.min(u16::MAX as usize) as u16, 0))
            .style(Style::default().fg(palette.text)),
        inner,
    );
    let hint = Line::from(Span::styled(
        "↑↓ Scroll  Home/End  Esc Back",
        Style::default().fg(palette.muted),
    ));
    frame.render_widget(
        Paragraph::new(hint).alignment(ratatui::layout::Alignment::Right),
        footer(area, 1),
    );
}

fn draw_help(frame: &mut Frame, area: Rect, palette: &Palette) {
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(" Zij · keyboard guide ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let entries = [
        ("Compose", "Enter sends · Shift+Enter inserts a line · @ adds files · / opens commands"),
        ("Sessions", "Tab opens sessions · Ctrl+N creates a session · Ctrl+C quits"),
        ("History", "Esc selects every transcript item · ↑/↓ or k/j moves · Home/End jumps"),
        ("Inspect", "Space reads recorded content · Enter opens available actions · f searches"),
        ("Selected item", "c copies · q quotes into the draft · e reuses a user message"),
        ("Files", "File diffs and tool output show only data recorded by the completed run"),
        ("Theme", "F2 cycles configured terminal palettes · F1 or Esc closes this guide"),
    ];
    let lines = entries
        .into_iter()
        .flat_map(|(heading, detail)| {
            [
                Line::from(Span::styled(
                    heading,
                    Style::default().fg(palette.aqua).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(detail, Style::default().fg(palette.text))),
                Line::from(""),
            ]
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn safe_terminal_text(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\u{1b}' => result.push('␛'),
            '\n' | '\t' => result.push(character),
            character if character.is_control() => result.push('�'),
            character => result.push(character),
        }
    }
    result
}

#[cfg(test)]
mod redesign_tests {
    use super::{
        composer_visual_cursor, draw_with, format_duration, render_row_lines, tool_result_metadata,
        tool_target,
    };
    use crate::settings::Settings;
    use crate::theme::Theme;
    use crate::tui::state::{App, Mode, Row};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn sample_app(theme: Theme) -> App {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut app = App::from_parts(
            runtime.handle().clone(),
            Settings { theme, ..Settings::default() },
            Vec::new(),
            None,
            false,
            Vec::new(),
            None,
        );
        let rows = vec![
            Row::User { id: "user-1".into(), text: "Please inspect this small example.".into() },
            Row::Tool {
                id: "tool-1".into(),
                name: "read".into(),
                status: "completed".into(),
                detail: "src/main.rs · 12 lines".into(),
                failed: false,
                diff: None,
                diff_path: None,
                diff_before: None,
                diff_after: None,
                review_changes: Vec::new(),
                input: Some("{\"path\":\"src/main.rs\"}".into()),
            },
            Row::Assistant {
                id: "assistant-1".into(),
                text: "The file defines the entry point.".into(),
            },
        ];
        for row in rows {
            app.push_row(row);
        }
        app.session_id = Some("fixture-session".into());
        app.mode = Mode::Home;
        app
    }

    fn snapshot(terminal: &Terminal<TestBackend>) -> String {
        terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn reference_viewports_render_in_both_themes_and_selection_states() {
        let sizes = [
            (30, 14),
            (36, 20),
            (56, 18),
            (80, 24),
            (100, 30),
            (115, 36),
            (116, 24),
            (116, 25),
            (120, 36),
            (160, 47),
        ];
        for theme in [Theme::Dark, Theme::Light] {
            for (width, height) in sizes {
                let mut app = sample_app(theme);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| draw_with(frame, &mut app, None)).unwrap();
                let home = snapshot(&terminal);
                assert!(home.contains("zij_"), "header missing at {width}x{height}");
                assert!(
                    home.contains("No recent sessions"),
                    "empty Home invented a session at {width}x{height}"
                );
                app.begin_pick().unwrap();
                app.move_pick(-1);
                terminal.draw(|frame| draw_with(frame, &mut app, None)).unwrap();
                let screen = snapshot(&terminal);
                assert_eq!(app.pick_at(), Some(1));
                assert!(screen.contains("▌"), "selected row has no marker at {width}x{height}");
                assert!(screen.contains("src/main.rs"), "tool target missing at {width}x{height}");
                assert!(
                    screen.contains("Selection") == (width >= 116 && height >= 25),
                    "selection inspector threshold wrong at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn home_scrolls_recent_session_selection_into_view() {
        let mut app = sample_app(Theme::Dark);
        app.sessions = (0..5)
            .map(|index| zij_client::protocol::SessionSummary {
                id: format!("session-{index}"),
                title: Some(format!("Recent project {index}")),
                ..zij_client::protocol::SessionSummary::default()
            })
            .collect();
        app.session_index = 4;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw_with(frame, &mut app, None)).unwrap();
        assert!(snapshot(&terminal).contains("Recent project 4"));
    }

    #[test]
    fn composer_cursor_uses_wrapped_display_rows_and_unicode_cell_width() {
        assert_eq!(composer_visual_cursor("abcdef", 5, 4), (1, 1));
        assert_eq!(composer_visual_cursor("ab\n界x", 6, 4), (1, 2));
        assert_eq!(composer_visual_cursor("界a", "界a".len(), 3), (1, 0));
    }

    #[test]
    fn tool_rows_use_recorded_targets_results_and_live_duration() {
        assert_eq!(
            tool_target("read", Some(r#"{"path":"src/lib.rs"}"#), None).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            tool_target("shell", Some(r#"{"command":"cargo test --workspace"}"#), None).as_deref(),
            Some("cargo test --workspace")
        );
        assert_eq!(
            tool_result_metadata("read", "completed", "one\ntwo\n", false, None),
            Some("2 lines".into())
        );
        assert_eq!(
            tool_result_metadata(
                "edit",
                "completed",
                "updated",
                false,
                Some("--- old\n+++ new\n-old\n+new\n")
            ),
            Some("+1 -1".into())
        );
        assert_eq!(tool_result_metadata("shell", "running", "", false, None), None);
        assert_eq!(
            tool_result_metadata("shell", "failed", "permission denied", true, None),
            Some("permission denied".into())
        );
        assert_eq!(format_duration(42), "42ms");
        assert_eq!(format_duration(1_800), "1.8s");

        let palette = crate::tui::palette::Palette::of(Theme::Dark);
        let row = Row::Tool {
            id: "tool:read-1".into(),
            name: "read".into(),
            status: "completed".into(),
            detail: "one\ntwo".into(),
            failed: false,
            diff: None,
            diff_path: Some("src/lib.rs".into()),
            diff_before: None,
            diff_after: None,
            review_changes: Vec::new(),
            input: Some(r#"{"path":"src/lib.rs"}"#.into()),
        };
        let row_text = |columns, duration| {
            render_row_lines(&row, &palette, columns, columns, duration)
                .0
                .iter()
                .flat_map(|line| line.spans.iter().map(|span| span.content.as_ref()))
                .collect::<String>()
        };
        assert!(!row_text(43, Some(1_800)).contains("2 lines"));
        assert!(row_text(44, None).contains("2 lines"));
        assert!(!row_text(63, Some(1_800)).contains("1.8s"));
        assert!(row_text(64, Some(1_800)).contains("1.8s"));
    }
}

/// The form for a question the model asked.
///
/// Laid out to make one thing obvious: what was asked, and what the model
/// suggested. The recommendation stays marked, because the model was asked to
/// put its own preference first and a list that hides which one that was throws
/// away the reason the ordering mattered.
///
/// The free-text field is always shown, even when there are options. Options are
/// suggestions — the tool description says so, and a form that only offers them
/// would make the model's narrowing look like a decision the user already made.
fn draw_question(
    frame: &mut Frame,
    area: Rect,
    form: &crate::tui::state::QuestionForm,
    palette: &Palette,
) {
    let Some(field) = form.questions.get(form.current) else { return };
    // Measured from what is about to be drawn rather than guessed. A fixed
    // height here was a clipping bug waiting for the next field to be added,
    // and `CONFIRM_LINES` already showed that lesson twice.
    let height = (3 + field.options.len() + 6).min(area.height as usize) as u16;
    let popup = sized_popup(area, height, 6, 24);

    let mut lines = Vec::new();
    if form.questions.len() > 1 {
        lines.push(Line::from(Span::styled(
            format!("question {} of {}", form.current + 1, form.questions.len()),
            Style::default().fg(palette.muted),
        )));
    }
    if let Some(header) = &field.header {
        lines.push(Line::from(Span::styled(
            header.clone(),
            Style::default().fg(palette.accent).add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::from(Span::styled(
        field.question.clone(),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    for (index, option) in field.options.iter().enumerate() {
        let selected = index == form.choice;
        let ticked = field.picked.contains(&index);
        let marker = if field.multiple {
            if ticked { "[x]" } else { "[ ]" }
        } else if selected {
            "\u{203A}"
        } else {
            " "
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {marker} "),
                Style::default().fg(if selected || ticked {
                    palette.accent
                } else {
                    palette.muted
                }),
            ),
            Span::styled(
                option.clone(),
                Style::default()
                    .fg(if selected { palette.accent } else { palette.text })
                    .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
            ),
        ]));
    }

    if !field.options.is_empty() {
        lines.push(Line::from(""));
    }
    // The text field carries a cursor only while it is the one receiving keys.
    // Two fields on one form with no focus indicator is a form you type an
    // answer into and then wonder why nothing happened.
    let caret = if form.typing { "\u{258F}" } else { " " };
    let field_style = if form.typing {
        Style::default().fg(palette.text)
    } else {
        Style::default().fg(palette.muted)
    };
    lines.push(Line::from(Span::styled(format!(" {caret} {}", form.typed), field_style)));
    lines.push(Line::from(Span::styled(
        if form.typing {
            "   typing - Tab to pick from the list"
        } else {
            "   picking - Tab to type instead"
        },
        Style::default().fg(palette.muted),
    )));
    lines.push(Line::from(Span::styled(
        " Enter answer · ↑↓ choose · Tab type · Esc dismiss",
        Style::default().fg(palette.muted),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(" the model asked ");
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).style(palette.base()).block(block), popup);
}
/// Rows in the confirm dialog, plus its two borders. Counted from the drawing
/// below rather than guessed — see [`draw_confirm`].
const CONFIRM_LINES: u16 = 13;

/// The confirmation for a revert that cannot be undone.
///
/// Red, because this is the one dialog in the app where the answer is not
/// recoverable. Everything it says is a fact the user can check: which message,
/// how much, and *why* there is no way back — the last one matters most, since a
/// rule the user cannot verify is a rule they cannot trust.
fn draw_confirm(
    frame: &mut Frame,
    area: Rect,
    confirm: &crate::tui::state::Confirm,
    palette: &Palette,
) {
    // Sized to the content, not guessed: a dialog whose Cancel button is clipped
    // off the bottom is not a dialog, it is a trapdoor.
    let popup = sized_popup(area, CONFIRM_LINES, 8, 40);

    let mut lines = vec![
        Line::from(Span::styled(
            confirm.headline(),
            Style::default().fg(palette.danger).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::raw("")),
        Line::from(Span::styled(
            format!("on: {}", confirm.preview),
            Style::default().fg(palette.muted).add_modifier(Modifier::ITALIC),
        )),
        Line::from(Span::styled(
            match &confirm.kind {
                crate::tui::state::ConfirmKind::RevertFrom { .. } => format!(
                    "{} and {} will be removed",
                    crate::tui::state::plural(confirm.removed_messages, "message"),
                    crate::tui::state::plural(confirm.removed_parts, "part")
                ),
                crate::tui::state::ConfirmKind::DeleteSession { .. } => {
                    "The session and its transcript will be deleted".to_owned()
                }
                crate::tui::state::ConfirmKind::RestoreReviewChanges { changes, .. } => {
                    format!("{} workspace file(s) will be restored", changes.len())
                }
                _ => "No transcript messages will be changed".to_owned(),
            },
            Style::default().fg(palette.muted),
        )),
        Line::from(Span::raw("")),
        Line::from(Span::styled(confirm.warning(), Style::default().fg(palette.warn))),
        Line::from(Span::styled(confirm.footnote(), Style::default().fg(palette.muted))),
        Line::from(Span::raw("")),
    ];

    // Cancel first, so the highlighted option is the safe one on open.
    for (index, label) in ["Cancel", "Revert anyway"].iter().enumerate() {
        let selected = index == confirm.choice;
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {} ", if selected { "›" } else { " " }),
                Style::default().fg(if selected { palette.accent } else { palette.muted }),
            ),
            Span::styled(
                (*label).to_string(),
                Style::default()
                    .fg(if selected { palette.accent } else { palette.text })
                    .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
            ),
        ]));
    }
    lines.push(Line::from(Span::styled(
        " ↑↓ choose · y revert · n cancel",
        Style::default().fg(palette.muted),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.danger))
        .title_style(Style::default().fg(palette.danger))
        .title(" permanent ");
    frame.render_widget(Paragraph::new(lines).style(palette.base()).block(block), popup);
}

/// The top line: the program name, and the sessions you could be in.
///
/// One session gets the plain header it always had. A tab bar of one is chrome
/// with nothing to do, and the title already says where you are.
/// Cuts to `limit` columns, ending in `…` when anything was removed.
fn truncate(text: &str, limit: usize) -> String {
    if text.width() <= limit {
        return text.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    let target = limit.saturating_sub(1);
    let mut cut = String::new();
    let mut used = 0;
    for character in text.chars() {
        let width = UnicodeWidthChar::width(character).unwrap_or(0);
        if used + width > target {
            break;
        }
        cut.push(character);
        used += width;
    }
    cut.push('…');
    cut
}

fn draw_transcript(frame: &mut Frame, area: Rect, app: &mut App, palette: &Palette) {
    let inner = area;
    app.transcript_area = area;

    app.viewport = inner.height.max(1) as usize;
    let mut prepared = Vec::with_capacity(app.rows.len());
    let mut offsets = Vec::with_capacity(app.rows.len());
    let mut total = 0usize;
    for (index, row) in app.rows.iter().enumerate() {
        let picked = Some(index) == app.pick_at();
        let content_width = inner.width.saturating_sub(2 + u16::from(picked)).max(1);
        let duration_ms = match row {
            Row::Tool { id, .. } => app.tool_duration_ms(id),
            _ => None,
        };
        let (mut lines, _) = render_row_lines(
            row,
            palette,
            content_width as usize,
            inner.width as usize,
            duration_ms,
        );
        if let Row::Reasoning { text, expanded, .. } = row {
            let count = text.lines().count().max(1);
            lines = vec![Line::from(Span::styled(
                if *expanded {
                    format!("thinking · {count} lines · Enter to collapse")
                } else {
                    format!("thinking · {count} lines · Enter to expand")
                },
                Style::default().fg(palette.muted).add_modifier(Modifier::ITALIC),
            ))];
            if *expanded {
                lines.extend(split_styled_text(
                    text,
                    Style::default().fg(palette.muted).add_modifier(Modifier::ITALIC),
                ));
            }
        }
        lines = split_embedded_newlines(lines);
        lines = sanitize_lines(lines);
        if picked {
            lines = picked_lines(lines, true, palette).0;
        }
        let arrived = app
            .row_age(index, std::time::Instant::now())
            .and_then(|age| motion::arrival_step(age, app.animations()));
        lines = mark_arrival(lines, arrived, palette);
        let height = wrapped_height(&lines, content_width as usize);
        if index > 0 {
            let adjacent_tools = matches!(app.rows.get(index - 1), Some(Row::Tool { .. }))
                && matches!(row, Row::Tool { .. });
            if !adjacent_tools {
                total = total.saturating_add(1);
            }
        }
        let start = total;
        total = total.saturating_add(height);
        offsets.push((start, total));
        prepared.push((lines, height));
    }
    app.transcript_height = total;
    app.transcript_row_offsets = offsets;
    if let Some(index) = app.pick_at()
        && let Some((start, end)) = app.transcript_row_offsets.get(index).copied()
    {
        if start < app.scroll {
            app.scroll = start;
        } else if end > app.scroll.saturating_add(app.viewport) {
            app.scroll = end.saturating_sub(app.viewport);
        }
        app.follow_bottom = false;
    } else if app.follow_bottom {
        app.scroll = app.scroll_max();
    } else {
        app.scroll = app.scroll.min(app.scroll_max());
    }
    let view_start = app.scroll;
    let view_end = view_start.saturating_add(inner.height as usize);
    let picking = app.pick_at();
    let mut y = 0usize;
    for (index, (lines, height)) in prepared.into_iter().enumerate() {
        if index > 0 {
            let adjacent_tools = matches!(app.rows.get(index - 1), Some(Row::Tool { .. }))
                && matches!(app.rows.get(index), Some(Row::Tool { .. }));
            if !adjacent_tools {
                y = y.saturating_add(1);
            }
        }
        let row_start = y;
        let row_end = row_start.saturating_add(height);
        y = row_end;
        if row_end <= view_start || row_start >= view_end {
            continue;
        }
        let visible_start = row_start.max(view_start);
        let visible_end = row_end.min(view_end);
        let rect = Rect {
            x: inner.x,
            y: inner.y.saturating_add((visible_start - view_start) as u16),
            width: inner.width,
            height: (visible_end - visible_start) as u16,
        };
        let selected = Some(index) == picking;
        let block = Block::default()
            .padding(Padding::horizontal(1))
            .style(Style::default().bg(palette.popup).fg(palette.text));
        let skip = (visible_start - row_start) as u16;
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: true })
                .scroll((skip, 0))
                .style(
                    Style::default()
                        .bg(if selected { palette.picked } else { palette.popup })
                        .fg(palette.text),
                )
                .block(block),
            rect,
        );
    }

    if app.rows.is_empty() {
        frame.render_widget(
            Paragraph::new("New session · type a request below")
                .style(Style::default().fg(palette.muted)),
            inner,
        );
    }
}

fn sanitize_lines(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            Line::from(
                line.spans
                    .into_iter()
                    .map(|span| Span::styled(safe_terminal_text(span.content.as_ref()), span.style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

fn split_styled_text(text: &str, style: Style) -> Vec<Line<'static>> {
    text.split('\n').map(|line| Line::from(Span::styled(line.to_owned(), style))).collect()
}

fn wrapped_height(lines: &[Line<'static>], width: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let width = width.max(1);
    lines
        .iter()
        .map(|line| {
            let text = line.spans.iter().map(|span| span.content.as_ref()).collect::<String>();
            let graphemes: Vec<&str> = text.graphemes(true).collect();
            let mut wrapped = 0usize;
            let mut current = 0usize;
            let mut index = 0usize;
            while index < graphemes.len() {
                let mut whitespace = 0usize;
                while index < graphemes.len() && wrap_whitespace(graphemes[index]) {
                    let glyph_width = UnicodeWidthStr::width(graphemes[index]);
                    if glyph_width <= width {
                        whitespace += glyph_width;
                    }
                    index += 1;
                }
                let start = index;
                let mut word_width = 0usize;
                while index < graphemes.len() && !wrap_whitespace(graphemes[index]) {
                    let glyph_width = UnicodeWidthStr::width(graphemes[index]);
                    if glyph_width <= width {
                        word_width += glyph_width;
                    }
                    index += 1;
                }
                if start == index {
                    break;
                }

                if word_width <= width && current > 0 && current + whitespace + word_width <= width
                {
                    current += whitespace + word_width;
                    continue;
                }
                if current > 0 {
                    wrapped += 1;
                    current = 0;
                }
                for grapheme in &graphemes[start..index] {
                    let glyph_width = UnicodeWidthStr::width(*grapheme);
                    if glyph_width == 0 || glyph_width > width {
                        continue;
                    }
                    if current > 0 && current + glyph_width > width {
                        wrapped += 1;
                        current = 0;
                    }
                    current += glyph_width;
                }
            }
            (wrapped
                + usize::from(
                    current > 0
                        || graphemes.is_empty()
                        || graphemes.iter().all(|g| wrap_whitespace(g)),
                ))
            .max(1)
        })
        .sum::<usize>()
        .max(1)
}

fn wrap_whitespace(grapheme: &str) -> bool {
    grapheme == "\u{200b}" || (grapheme != "\u{00a0}" && grapheme.chars().all(char::is_whitespace))
}

fn split_embedded_newlines(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let mut result = Vec::new();
    for line in lines {
        let mut parts: Vec<Vec<Span<'static>>> = vec![Vec::new()];
        for span in line.spans {
            let pieces: Vec<&str> = span.content.split('\n').collect();
            for (index, piece) in pieces.iter().enumerate() {
                if index > 0 {
                    parts.push(Vec::new());
                }
                parts
                    .last_mut()
                    .expect("line exists")
                    .push(Span::styled((*piece).to_owned(), span.style));
            }
        }
        result.extend(parts.into_iter().map(Line::from));
    }
    result
}

/// The fork/revert menu, anchored on the transcript.
///
/// Two actions and a preview of the message they act on. The preview matters:
/// without it, confirming a revert that deletes most of a conversation is a leap
/// of faith.
fn draw_message_menu(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    menu: &crate::tui::state::MessageMenu,
    palette: &Palette,
) {
    let popup = sized_popup(area, menu.actions().len().saturating_add(4) as u16, 10, 32);

    let mut lines = vec![Line::from(Span::styled(
        format!(" on: {}", safe_terminal_text(&menu.preview)),
        Style::default().fg(palette.muted).add_modifier(Modifier::ITALIC),
    ))];
    for (index, action) in menu.actions().iter().enumerate() {
        let selected = index == menu.choice;
        let (label, _, shortcut) = action.entry();
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {} ", if selected { "›" } else { " " }),
                Style::default().fg(palette.accent),
            ),
            Span::styled(
                format!("{}  {}", shortcut.map_or("  ".to_owned(), |key| key.to_string()), label),
                Style::default()
                    .fg(if selected { palette.accent } else { palette.text })
                    .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
            ),
        ]));
    }
    lines.push(Line::from(Span::styled(
        " ↑↓ move · Enter/shortcut select · Esc close",
        Style::default().fg(palette.muted),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title_style(Style::default().fg(palette.muted))
        .title(" message ");
    let _ = app;
    frame.render_widget(Paragraph::new(lines).style(palette.base()).block(block), popup);
}

/// Marks the row the picker is on.
///
/// A `▌` gutter plus a raised surface. The gutter matters: a picked row that
/// only changes colour is invisible on a transcript where four other rows are
/// already coloured, and a selection you cannot see is a selection you cannot
/// trust.
///
/// Muted text is lifted to body on a picked row. Selection is meant to make a
/// row more legible, and painting a background *under* it does the opposite for
/// anything dim: the contrast drops the moment you select the row you were
/// reading. `tests/theme.rs` measures this rather than assuming it.
fn picked_lines(
    lines: Vec<Line<'static>>,
    picked: bool,
    palette: &Palette,
) -> (Vec<Line<'static>>, Option<Style>) {
    if !picked {
        return (lines, None);
    }
    let marked: Vec<Line<'static>> = lines
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::styled("▌", Style::default().fg(palette.accent))];
            spans.extend(line.spans.into_iter().map(|span| lift_muted(span, palette)));
            Line::from(spans)
        })
        .collect();
    (marked, Some(Style::default().bg(palette.picked)))
}

fn tool_target(name: &str, input: Option<&str>, path: Option<&str>) -> Option<String> {
    if let Some(path) = path.filter(|path| !path.trim().is_empty()) {
        return Some(path.to_owned());
    }
    let value = serde_json::from_str::<serde_json::Value>(input?).ok()?;
    let keys: &[&str] = if name.eq_ignore_ascii_case("shell") || name.eq_ignore_ascii_case("bash") {
        &["command", "cmd", "executable"]
    } else {
        &["path", "file", "url", "uri", "query", "name"]
    };
    keys.iter()
        .find_map(|key| value.get(key).and_then(serde_json::Value::as_str))
        .map(|target| target.lines().next().unwrap_or_default().trim().to_owned())
        .filter(|target| !target.is_empty())
}

fn tool_result_metadata(
    name: &str,
    status: &str,
    detail: &str,
    failed: bool,
    diff: Option<&str>,
) -> Option<String> {
    if status == "running" {
        return None;
    }
    if failed {
        return detail
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .map(safe_terminal_text);
    }
    if let Some(diff) = diff {
        let added =
            diff.lines().filter(|line| line.starts_with('+') && !line.starts_with("+++")).count();
        let removed =
            diff.lines().filter(|line| line.starts_with('-') && !line.starts_with("---")).count();
        return Some(format!("+{added} -{removed}"));
    }
    if name.eq_ignore_ascii_case("read") {
        let lines = detail.lines().count();
        return Some(format!("{lines} {}", if lines == 1 { "line" } else { "lines" }));
    }
    let first = detail.lines().find(|line| !line.trim().is_empty())?.trim();
    Some(safe_terminal_text(first))
}

fn format_duration(milliseconds: u64) -> String {
    if milliseconds < 1_000 {
        format!("{milliseconds}ms")
    } else {
        format!("{:.1}s", milliseconds as f64 / 1_000.0)
    }
}

/// Repaints a row's spans to say it has just arrived.
///
/// A terminal has no alpha channel, so a fade cannot be a fade — it has to be a
/// change of colour between a few states. This is three: the row's own colours,
/// then the palette's `arriving`, then `arriving` and bold.
///
/// A span that already names a colour keeps it, because that colour is a
/// statement about what the text *is* - a failed tool, a cost, the user's own
/// voice - and a row that has just failed should still read as *failed*.
///
/// The exception is `muted`, which is the *absence* of a statement rather than
/// one: notices, row labels, book-keeping. Replacing it says nothing false, and
/// without the exception the mark was nearly invisible, because most of the
/// transcript is muted and "keep the colour" meant "change nothing".
fn mark_arrival(
    lines: Vec<Line<'static>>,
    step: Option<u8>,
    palette: &Palette,
) -> Vec<Line<'static>> {
    let Some(step) = step else { return lines };
    lines
        .into_iter()
        .map(|line| {
            let spans = line
                .spans
                .into_iter()
                .map(|span| Span::styled(span.content, arrival_style(step, span.style, palette)))
                .collect::<Vec<_>>();
            Line::from(spans).style(line.style)
        })
        .collect()
}

fn arrival_style(step: u8, base: Style, palette: &Palette) -> Style {
    let bold = if step == 3 { Modifier::BOLD } else { Modifier::empty() };
    // `muted` is the *absence* of a statement — notices, labels, bookkeepping —
    // so replacing it says nothing false. Every other colour is a statement
    // about what the text is: a failure, a cost, the user's own voice. Those keep
    // their colour and gain only the weight.
    //
    // Without this distinction the mark was almost invisible: a notice row is
    // muted on every variant, so "keep the colour" meant "change nothing" for
    // most of the transcript.
    match base.fg {
        None => base.fg(palette.arriving).add_modifier(bold),
        Some(color) if color == palette.muted => base.fg(palette.arriving).add_modifier(bold),
        _ => base.add_modifier(bold),
    }
}

/// Rewrites `muted` as `text`, leaving everything else alone.
///
/// Deliberately narrow: the point is to recover contrast on a raised surface,
/// not to restyle the row. Any other transformation would be the selection
/// deciding how the content looks, which is not a selection's business.
fn lift_muted(span: Span<'static>, palette: &Palette) -> Span<'static> {
    if span.style.fg != Some(palette.muted) {
        return span;
    }
    Span::styled(span.content, span.style.fg(palette.text))
}

/// One line of a message, for the menu's preview.
///
/// Collapses whitespace so a multi-line paste does not blow the popup open, and
/// cuts on a word boundary — a preview ending mid-word reads as a truncation
/// bug rather than a design decision.
#[must_use]
pub fn preview(text: &str) -> String {
    const LIMIT: usize = 56;
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= LIMIT {
        return collapsed;
    }
    let cut: String = collapsed.chars().take(LIMIT).collect();
    let cut = match cut.rfind(' ') {
        Some(at) if at > LIMIT / 2 => cut[..at].to_string(),
        _ => cut,
    };
    format!("{cut}…")
}

/// The lines of one row, and the item-level style it needs.
fn render_row_lines(
    row: &Row,
    palette: &Palette,
    content_width: usize,
    transcript_columns: usize,
    duration_ms: Option<u64>,
) -> (Vec<Line<'static>>, Option<Style>) {
    match row {
        Row::User { text, .. } => (
            vec![
                Line::from(Span::styled(
                    "you  ",
                    Style::default().fg(palette.accent).add_modifier(Modifier::BOLD),
                )),
                Line::from(safe_terminal_text(text)),
            ],
            None,
        ),
        Row::Assistant { text, .. } => (
            vec![
                // Muted, not green. It used to be green, which made green mean
                // both "the machine talking" and "this tool succeeded"; two
                // meanings and one colour, so the reader had to guess which. The
                // label already says `ai` in letters.
                Line::from(Span::styled(
                    "ai   ",
                    Style::default().fg(palette.muted).add_modifier(Modifier::BOLD),
                )),
                Line::from(safe_terminal_text(text)),
            ],
            None,
        ),
        Row::Reasoning { text, .. } => (
            vec![
                Line::from(Span::styled("think", Style::default().fg(palette.muted))),
                Line::from(Span::styled(
                    safe_terminal_text(text),
                    Style::default().fg(palette.muted).add_modifier(Modifier::ITALIC),
                )),
            ],
            None,
        ),
        Row::Tool { name, status, detail, failed, diff, diff_path, input, .. } => {
            let (marker, colour) = match (status.as_str(), failed) {
                (_, true) => ("✗", palette.danger),
                ("completed", false) => ("✓", palette.ok),
                ("error", false) => ("✗", palette.danger),
                ("pending", _) => ("·", palette.muted),
                _ => ("→", palette.warn),
            };
            let target = tool_target(name, input.as_deref(), diff_path.as_deref());
            let mut label = format!("{marker} {}", safe_terminal_text(name));
            if let Some(target) = target.as_deref() {
                label.push(' ');
                label.push_str(&safe_terminal_text(target));
            } else {
                label.push(' ');
                label.push_str(&safe_terminal_text(status));
            }
            let duration =
                (transcript_columns >= 64).then(|| duration_ms.map(format_duration)).flatten();
            let metadata = (transcript_columns >= 44)
                .then(|| tool_result_metadata(name, status, detail, *failed, diff.as_deref()))
                .flatten()
                .and_then(|metadata| {
                    let max = content_width
                        .saturating_sub(10 + duration.as_ref().map_or(0, |text| text.width()));
                    (max >= 4).then(|| truncate(&metadata, max))
                });
            let suffix_width = metadata.as_ref().map_or(0, |text| text.width())
                + duration.as_ref().map_or(0, |text| text.width())
                + usize::from(metadata.is_some() || duration.is_some())
                + usize::from(metadata.is_some() && duration.is_some());
            let label_limit = content_width.saturating_sub(suffix_width);
            let label = truncate(&label, label_limit);
            let mut spans = vec![Span::styled(
                label.clone(),
                Style::default().fg(colour).add_modifier(Modifier::BOLD),
            )];
            let remaining = content_width.saturating_sub(label.width() + suffix_width);
            if metadata.is_some() || duration.is_some() {
                if remaining > 0 {
                    spans.push(Span::raw(" ".repeat(remaining)));
                } else {
                    spans.push(Span::raw(" "));
                }
                if let Some(metadata) = metadata {
                    spans.push(Span::styled(
                        metadata,
                        Style::default().fg(if *failed { palette.danger } else { palette.muted }),
                    ));
                    if duration.is_some() {
                        spans.push(Span::raw(" "));
                    }
                }
                if let Some(duration) = duration {
                    spans.push(Span::styled(duration, Style::default().fg(palette.muted)));
                }
            }
            let mut lines = vec![Line::from(spans)];
            // What the call changed, for `edit` and `write`. Both record
            // `before` and `after` in their metadata and the part carries it
            // durably, so the transcript could always have shown this and did
            // not: a file edit reported as "Updated src/main.rs (4 bytes)".
            //
            // Collapsed to a header line here; the full diff is what `/diff`
            // opens. Inlining a full patch under every tool call would bury the
            // conversation.
            if let Some(diff) = diff {
                let label = diff_path
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .map(safe_terminal_text)
                    .unwrap_or_else(|| "file".to_owned());
                lines.push(Line::from(Span::styled(
                    format!(
                        "  {label} — {} changed, /diff to read",
                        safe_terminal_text(diff).lines().count()
                    ),
                    Style::default().fg(palette.muted),
                )));
            }
            (lines, None)
        }
        Row::Step { text, cost, .. } => (
            vec![Line::from(Span::styled(
                format!("  {}", safe_terminal_text(text)),
                // Cost is the part worth noticing, so it gets the only colour on
                // the row. Everything else about a step is bookkeeping.
                Style::default()
                    .fg(if *cost > 0.0 { palette.warn } else { palette.muted })
                    .add_modifier(Modifier::ITALIC),
            ))],
            None,
        ),
        Row::Notice { text } => {
            // Split on newlines rather than embedding them in one `Line`.
            //
            // A `Span` holds a `String` and ratatui paints it as characters, so a
            // `\n` in the middle is a control character in a cell, not a line
            // break. `/stats` put a total and a breakdown in one notice, and it
            // rendered as mojibake. The split belongs here rather than in each
            // caller.
            let style = Style::default().fg(palette.muted).add_modifier(Modifier::ITALIC);
            let safe_text = safe_terminal_text(text);
            let lines: Vec<Line> = safe_text
                .lines()
                .enumerate()
                .map(|(index, line)| {
                    // The marker goes on the first line only, so a continuation
                    // reads as belonging to the notice above it rather than as a
                    // notice of its own.
                    // Non-breaking spaces preserve the continuation indent
                    // through Paragraph's `Wrap { trim: true }` processing.
                    let prefix = if index == 0 { "· " } else { "\u{00a0}\u{00a0}" };
                    Line::from(Span::styled(format!("{prefix}{line}"), style))
                })
                .collect();
            (lines, None)
        }
    }
}

/// The open diff: what a file looked like before and after the session touched it.
///
/// `Clear`ed, and drawn last of the passive overlays, for the reason every other
/// full-screen panel here is: a half-covered transcript invites the reader to
/// think the panel ends where the window does.
fn draw_diff(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let Some(open) = app.diff() else { return };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(format!(" {} ", safe_terminal_text(&open.path)));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let safe_body = safe_terminal_text(&open.body);
    let lines: Vec<Line> = safe_body.lines().map(|line| diff_line(line, palette)).collect();
    // Clamped to the content rather than trusted: `diff_scroll` survives a
    // resize, and a taller diff on the next frame would otherwise start below
    // its own end.
    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let scroll = app.diff_scroll.min(max_scroll);
    let visible: Vec<Line> = lines.into_iter().skip(scroll).take(inner.height as usize).collect();
    frame.render_widget(List::new(visible), inner);

    // The close hint sits in the bottom border rather than taking a row from
    // the diff, which is the content the user came to read.
    frame.render_widget(
        Paragraph::new(Span::styled(" esc to close", Style::default().fg(palette.muted))),
        footer(area, 1),
    );
}

fn draw_review(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let Some(review) = app.review() else { return };
    let Some(turn) = review.turns.get(review.selected_turn) else { return };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(
            " turn review · [ ] turn · ↑↓ file · Enter inspect · r restore file · R restore turn · Esc close ",
        );
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let mut lines = vec![Line::from(Span::styled(
        format!("Turn {}/{} · {}", review.selected_turn + 1, review.turns.len(), turn.prompt),
        Style::default().fg(palette.accent).add_modifier(Modifier::BOLD),
    ))];
    lines.push(Line::from(Span::styled(
        format!("Tool results ({})", turn.results.len()),
        Style::default().fg(palette.accent).add_modifier(Modifier::BOLD),
    )));
    if turn.results.is_empty() {
        lines.push(Line::from(Span::styled("  none", Style::default().fg(palette.muted))));
    } else {
        for result in &turn.results {
            let marker = if result.failed { "✗" } else { "✓" };
            let style =
                Style::default().fg(if result.failed { palette.danger } else { palette.ok });
            lines.push(Line::from(vec![
                Span::styled(format!("  {marker} "), style),
                Span::styled(result.name.clone(), style.add_modifier(Modifier::BOLD)),
                Span::styled(format!(" · {}", result.status), Style::default().fg(palette.muted)),
            ]));
            for line in result.detail.lines().take(8) {
                lines.push(Line::from(Span::styled(
                    format!("    {line}"),
                    Style::default().fg(if result.failed { palette.danger } else { palette.text }),
                )));
            }
            if result.detail.lines().count() > 8 {
                lines.push(Line::from(Span::styled(
                    "    … remaining output is omitted from this view",
                    Style::default().fg(palette.muted),
                )));
            }
        }
    }
    lines.push(Line::from(Span::styled(
        format!("Changed files ({})", turn.changes.len()),
        Style::default().fg(palette.accent).add_modifier(Modifier::BOLD),
    )));
    if turn.changes.is_empty() {
        lines.push(Line::from(Span::styled("  none", Style::default().fg(palette.muted))));
    } else {
        lines.extend(turn.changes.iter().enumerate().map(|(index, change)| {
            let selected = index == review.selected;
            let before = change.before.as_deref().unwrap_or_default();
            let after = change.after.as_deref().unwrap_or_default();
            let before_lines = before.lines().count();
            let after_lines = after.lines().count();
            let additions = after_lines.saturating_sub(before_lines);
            Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    Style::default().fg(palette.accent),
                ),
                Span::styled(
                    change.path.clone(),
                    Style::default()
                        .fg(if selected { palette.accent } else { palette.text })
                        .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                ),
                Span::styled(
                    format!("  {} → {} lines", before_lines, after_lines),
                    Style::default().fg(if additions > 0 { palette.ok } else { palette.muted }),
                ),
            ])
        }));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Colours a diff line by its gutter, and nothing else.
///
/// The colour has to come from the line's own first character rather than from
/// the text: a deleted line of source can contain the word "error", and colouring
/// by content would mark it as something it is not.
fn diff_line(line: &str, palette: &Palette) -> Line<'static> {
    let safe = safe_terminal_text(line);
    let colour = match safe.get(..2) {
        Some("+ ") | Some("++") => palette.ok,
        Some("- ") | Some("--") => palette.danger,
        Some("@@") => palette.accent,
        Some("| ") => palette.muted,
        _ => palette.text,
    };
    Line::from(Span::styled(safe, Style::default().fg(colour)))
}

fn draw_navigation_panel(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    match app.mode() {
        ModeKind::Sessions => draw_sessions(frame, area, app, palette),
        ModeKind::Jobs => draw_jobs(frame, area, app, palette),
        ModeKind::Skills => draw_skills(frame, area, app, palette),
        ModeKind::Files => draw_files(frame, area, app, palette),
        ModeKind::Plan => draw_plan(frame, area, app, palette),
        ModeKind::Checkpoints => draw_checkpoints(frame, area, app, palette),
        _ => {}
    }
}

fn draw_files(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let matching = app.matching_files();
    if matching.is_empty() {
        let title = format!(" @ files · {} ", app.file_filter);
        frame.render_widget(
            Paragraph::new("No matching files · Esc close · type to filter")
                .style(palette.base())
                .block(Block::default().borders(Borders::ALL).title(title)),
            area,
        );
        return;
    }
    let items = matching
        .iter()
        .filter_map(|index| app.file_candidates.get(*index))
        .enumerate()
        .map(|(index, path)| {
            let selected = index == app.file_index;
            let checked = app.file_selected.contains(path);
            ListItem::new(Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    Style::default().fg(palette.accent),
                ),
                Span::styled(
                    if checked { "[x] " } else { "[ ] " },
                    Style::default().fg(if checked { palette.aqua } else { palette.muted }),
                ),
                Span::styled(
                    path.clone(),
                    Style::default()
                        .fg(if selected { palette.accent } else { palette.text })
                        .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                ),
            ]))
        })
        .collect::<Vec<_>>();
    let columns = if area.width >= 96 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(100), Constraint::Length(0)])
            .split(area)
    };
    let mut state = ListState::default();
    state.select(Some(app.file_index.min(items.len().saturating_sub(1))));
    frame.render_stateful_widget(
        List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(palette.border))
                    .title_style(Style::default().fg(palette.muted))
                    .title(format!(
                        " @ files · {} selected · Enter attach · Space mark · type filter ",
                        app.file_selected.len()
                    )),
            )
            .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
        columns[0],
        &mut state,
    );
    if columns[1].width > 0 {
        let selected_path =
            matching.get(app.file_index).and_then(|index| app.file_candidates.get(*index));
        let preview = selected_path.map_or_else(
            || "Select a file to preview it.".to_owned(),
            |relative| {
                let path = std::env::current_dir().ok().map(|root| root.join(relative));
                let Some(path) = path else { return "Workspace is unavailable.".to_owned() };
                let Ok(metadata) = std::fs::metadata(&path) else {
                    return "File is unavailable or outside the current workspace.".to_owned();
                };
                if metadata.len() > crate::tui::context::MAX_TEXT_FILE_BYTES {
                    return format!(
                        "{}\n\nPreview skipped: file is larger than {} KiB.",
                        relative,
                        crate::tui::context::MAX_TEXT_FILE_BYTES / 1024
                    );
                }
                match std::fs::read(&path) {
                    Ok(bytes) if bytes.iter().any(|byte| *byte == 0) => {
                        format!("{}\n\nBinary file · {} bytes", relative, metadata.len())
                    }
                    Ok(bytes) => {
                        let text = String::from_utf8_lossy(&bytes);
                        let text = text.chars().take(8_000).collect::<String>();
                        format!("{}\n\n{}", relative, text)
                    }
                    Err(error) => format!("{}\n\nPreview failed: {error}", relative),
                }
            },
        );
        frame.render_widget(
            Paragraph::new(safe_terminal_text(&preview))
                .style(palette.base())
                .wrap(Wrap { trim: false })
                .block(Block::default().borders(Borders::ALL).title(" preview ")),
            columns[1],
        );
    }
}

fn draw_plan(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let complete = app.plan_steps.iter().filter(|step| step.complete).count();
    let status = if app.plan_approved { "approved" } else { "draft" };
    let title = format!(" Plan · {status} · {complete}/{} done ", app.plan_steps.len());
    if app.plan_steps.is_empty() {
        frame.render_widget(
            Paragraph::new("No plan yet · use /plan <task>")
                .style(palette.base())
                .block(Block::default().borders(Borders::ALL).title(title)),
            area,
        );
        return;
    }
    let items = app
        .plan_steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let selected = index == app.plan_index;
            let marker = if step.complete { "[x]" } else { "[ ]" };
            let dependency_label = if step.depends_on.is_empty() {
                String::new()
            } else {
                format!(
                    " ← #{}",
                    step.depends_on.iter().map(usize::to_string).collect::<Vec<_>>().join(", #")
                )
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    Style::default().fg(palette.accent),
                ),
                Span::styled(
                    format!("{marker} "),
                    Style::default().fg(if step.complete { palette.ok } else { palette.muted }),
                ),
                Span::styled(
                    format!("{}{}", step.text, dependency_label),
                    Style::default()
                        .fg(if selected { palette.accent } else { palette.text })
                        .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                ),
            ]))
        })
        .collect::<Vec<_>>();
    let mut state = ListState::default();
    state.select(Some(app.plan_index.min(items.len().saturating_sub(1))));
    frame.render_stateful_widget(
        List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(palette.border))
                    .title_style(Style::default().fg(palette.muted))
                    .title(format!(
                        "{title} · Space toggle · /implement approves and runs · Esc close"
                    )),
            )
            .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
        area,
        &mut state,
    );
}

fn draw_checkpoints(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let items = app
        .checkpoints
        .iter()
        .enumerate()
        .map(|(index, checkpoint)| {
            let selected = index == app.checkpoint_index;
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(
                        if selected { "› " } else { "  " },
                        Style::default().fg(palette.accent),
                    ),
                    Span::styled(
                        checkpoint.name.clone(),
                        Style::default()
                            .fg(if selected { palette.accent } else { palette.text })
                            .add_modifier(if selected {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                ]),
                Line::from(Span::styled(
                    format!(
                        "  {} tracked · {} untracked file(s)",
                        if checkpoint.commit.is_some() { "includes" } else { "no" },
                        checkpoint.files.len()
                    ),
                    Style::default().fg(palette.muted),
                )),
            ])
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("No checkpoints yet · /checkpoint [name]")
                .style(palette.base())
                .block(Block::default().borders(Borders::ALL).title(" Checkpoints ")),
            area,
        );
        return;
    }
    let mut state = ListState::default();
    state.select(Some(app.checkpoint_index.min(items.len().saturating_sub(1))));
    frame.render_stateful_widget(
        List::new(items)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(palette.border))
                    .title_style(Style::default().fg(palette.muted))
                    .title(" Checkpoints · Enter apply · changes merge into worktree "),
            )
            .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
        area,
        &mut state,
    );
}

fn draw_sessions(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let compact = area.width < 52;
    let visible = app.visible_session_entries();
    let items: Vec<ListItem> = visible
        .iter()
        .enumerate()
        .map(|(index, (source_index, depth))| {
            let session = &app.sessions[*source_index];
            let selected = index == app.session_index;
            let title = session.title.clone().unwrap_or_else(|| "(untitled)".into());
            let tree_prefix = if app.session_tree {
                format!("{}↳ ", "  ".repeat((*depth).min(8)))
            } else {
                String::new()
            };
            let pin_prefix = if session.pinned { "★ " } else { "" };
            let title_style = Style::default()
                .fg(if selected { palette.accent } else { palette.text })
                .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() });
            if compact {
                let running = app.is_running(&session.id);
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if selected { "› " } else { "  " },
                            Style::default().fg(palette.accent),
                        ),
                        Span::styled(
                            truncate(
                                &format!("{tree_prefix}{pin_prefix}{title}"),
                                area.width.saturating_sub(5) as usize,
                            ),
                            title_style,
                        ),
                        Span::styled(
                            if running { " ●" } else { "" },
                            Style::default().fg(palette.warn),
                        ),
                    ]),
                    Line::from(Span::styled(
                        format!(
                            "  {} · {} in / {} out",
                            short(&session.id),
                            session.tokens.input,
                            session.tokens.output
                        ),
                        Style::default().fg(palette.muted),
                    )),
                ])
            } else {
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{}  ", short(&session.id)),
                        Style::default().fg(palette.muted),
                    ),
                    Span::styled(format!("{tree_prefix}{pin_prefix}{title}"), title_style),
                    Span::styled(
                        format!("  {} in / {} out", session.tokens.input, session.tokens.output),
                        Style::default().fg(palette.muted),
                    ),
                ]))
            }
        })
        .collect();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .title_style(Style::default().fg(palette.muted))
        .title(format!(
            " {}{}{} · ↑↓ select · / filter · t tree/list · Enter open · Esc back ",
            if app.session_tree { "session tree" } else { "sessions" },
            if app.session_filtering { "filter: " } else { "" },
            app.session_filter
        ));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(if app.sessions.is_empty() {
                "No sessions yet.".to_string()
            } else {
                "No sessions match this filter.".to_string()
            })
            .style(palette.base())
            .block(block),
            area,
        );
        return;
    }
    let mut state = ListState::default();
    state.select(Some(app.session_index.min(items.len() - 1)));
    frame.render_stateful_widget(
        List::new(items)
            .block(block)
            .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
        area,
        &mut state,
    );
}

fn draw_skills(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let width = app.skills.iter().map(|skill| skill.name.len()).max().unwrap_or(0);
    let compact = area.width < 60;
    let items: Vec<ListItem> = app
        .skills
        .iter()
        .enumerate()
        .map(|(index, skill)| {
            let selected = index == app.skill_index;
            let name_style = Style::default()
                .fg(if selected { palette.accent } else { palette.text })
                .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() });
            if compact {
                let description = skill.description.trim();
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if selected { "› " } else { "  " },
                            Style::default().fg(palette.accent),
                        ),
                        Span::styled(
                            truncate(&skill.name, area.width.saturating_sub(4) as usize),
                            name_style,
                        ),
                    ]),
                    Line::from(Span::styled(
                        format!(
                            "  {}",
                            truncate(description, area.width.saturating_sub(4) as usize)
                        ),
                        Style::default().fg(palette.muted),
                    )),
                ])
            } else {
                let mut spans = vec![Span::styled(format!("{:<width$}  ", skill.name), name_style)];
                if !skill.description.trim().is_empty() {
                    spans.push(Span::styled(
                        skill.description.clone(),
                        Style::default().fg(palette.muted),
                    ));
                }
                ListItem::new(Line::from(spans))
            }
        })
        .collect();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .title_style(Style::default().fg(palette.muted))
        .title(" skills · ↑↓ select · Enter name it · Esc back ");
    let mut state = ListState::default();
    if !app.skills.is_empty() {
        state.select(Some(app.skill_index.min(app.skills.len() - 1)));
    }
    frame.render_stateful_widget(
        List::new(items)
            .block(block)
            .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
        area,
        &mut state,
    );
}

fn draw_jobs(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let compact = area.width < 60;
    let items: Vec<ListItem> = app
        .jobs
        .iter()
        .enumerate()
        .map(|(index, job)| {
            let selected = index == app.jobs_index;
            let (state, colour) = match job.outcome {
                neurust_shell::Outcome::Running => ("running", palette.accent),
                neurust_shell::Outcome::Exited(0) => ("ok", palette.ok),
                neurust_shell::Outcome::Exited(_) => ("failed", palette.danger),
                neurust_shell::Outcome::Killed => ("stopped", palette.warn),
                neurust_shell::Outcome::Interrupted => ("interrupted", palette.warn),
            };
            let command_style = Style::default()
                .fg(if selected { palette.accent } else { palette.text })
                .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() });
            if compact {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            if selected { "› " } else { "  " },
                            Style::default().fg(palette.accent),
                        ),
                        Span::styled(
                            truncate(&job.command, area.width.saturating_sub(4) as usize),
                            command_style,
                        ),
                    ]),
                    Line::from(Span::styled(
                        format!("  {} · {state}", short(&job.id)),
                        Style::default().fg(colour),
                    )),
                ])
            } else {
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{}  ", short(&job.id)),
                        Style::default().fg(palette.muted),
                    ),
                    Span::styled(job.command.clone(), command_style),
                    Span::styled(format!("  {state}"), Style::default().fg(colour)),
                ]))
            }
        })
        .collect();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .title_style(Style::default().fg(palette.muted))
        .title(" background commands · ↑↓ select · Enter watch · Esc back ");
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("Nothing running in the background.").style(palette.base()).block(block),
            area,
        );
        return;
    }
    let mut state = ListState::default();
    state.select(Some(app.jobs_index.min(app.jobs.len().saturating_sub(1))));
    frame.render_stateful_widget(
        List::new(items)
            .block(block)
            .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
        area,
        &mut state,
    );
}

/// One command's output, live.
///
/// Full-screen, because a build log is longer than any panel and reading a
/// truncated one is the whole problem. The header carries the state, so the
/// answer to "is it done" is not something you have to scroll to the bottom to
/// find.
fn draw_output(frame: &mut Frame, area: Rect, app: &mut App, palette: &Palette) {
    let Some(view) = app.output_mut() else { return };
    // Two rows of border, one of which is the footer.
    view.viewport = area.height.saturating_sub(3).max(1) as usize;

    let outcome = match view.outcome {
        None => "running".to_string(),
        Some(neurust_shell::Outcome::Exited(0)) => "finished".to_string(),
        Some(neurust_shell::Outcome::Exited(code)) => format!("exit {code}"),
        Some(neurust_shell::Outcome::Killed) => "stopped".to_string(),
        Some(neurust_shell::Outcome::Interrupted) => "interrupted".to_string(),
        Some(neurust_shell::Outcome::Running) => "running".to_string(),
    };

    let mut title = format!(" {} · {} · {outcome} ", view.command, short(&view.id));
    if view.dropped() > 0 {
        // Said out loud, because a log missing its start looks complete.
        write!(title, "· {} earlier lines dropped ", view.dropped()).ok();
    }
    if view.behind > 0 {
        write!(title, "· {} unread ", view.behind).ok();
    }

    let lines: Vec<Line> = view
        .visible()
        .iter()
        .map(|line| Line::from(Span::styled(line.clone(), Style::default().fg(palette.text))))
        .collect();
    let footer = if view.following() {
        " ↓ following · s stop · Esc back "
    } else {
        " ↑↓ scroll · End follow · s stop · Esc back "
    };

    // `Clear` first. A block's style paints its borders, not its interior, so
    // without this the transcript shows through the middle of the log and a
    // short piece of output reads as if that were all of it.
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .style(palette.base())
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(palette.border))
                    .title_style(Style::default().fg(palette.muted))
                    .title(title)
                    .title_bottom(Line::from(Span::styled(
                        footer,
                        Style::default().fg(palette.muted),
                    ))),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_permission(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    ask: &crate::tui::state::Ask,
    palette: &Palette,
) {
    let capability = permission_capability(ask);
    let sandbox = permission_boundary_metadata(ask)
        .and_then(|metadata| metadata.get("sandbox_mode"))
        .and_then(serde_json::Value::as_str);
    let network = permission_boundary_metadata(ask)
        .and_then(|metadata| metadata.get("network_scope"))
        .and_then(serde_json::Value::as_str);
    let policy_line = permission_policy_line(ask, capability.as_deref(), sandbox, network);
    let popup = sized_popup(area, if ask.message.is_some() { 14 } else { 11 }, 8, 30);
    let height = popup.height;

    let mut lines = vec![
        Line::from(Span::styled(
            "Permission required",
            Style::default().fg(palette.warn).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("  action:  {}", ask.action)),
        Line::from(format!("  targets: {}", ask.resources.join(", "))),
        Line::from(policy_line),
        Line::from(ask.message.as_deref().unwrap_or("")),
        Line::from(""),
        Line::from(Span::styled(
            "  y  allow once     a  allow always     n  reject",
            Style::default().fg(palette.accent),
        )),
        Line::from(Span::styled(
            format!("  session {}", short(app.session_id.as_deref().unwrap_or("—"))),
            Style::default().fg(palette.muted),
        )),
    ];
    lines.truncate(height as usize - 2);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).style(palette.base()).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(palette.warn))
                .title_style(Style::default().fg(palette.warn))
                .title(" zij "),
        ),
        popup,
    );
}

fn permission_policy_line(
    ask: &crate::tui::state::Ask,
    capability: Option<&str>,
    metadata_sandbox: Option<&str>,
    metadata_network: Option<&str>,
) -> String {
    let Some(capability) = capability else {
        return "  policy:    use /policy for the full session boundary".to_string();
    };
    let selection = ask.policy.as_ref().and_then(|policy| {
        let capability = match capability {
            "workspace_fs" => crate::security_policy::SandboxCapability::WorkspaceFs,
            "shell" => crate::security_policy::SandboxCapability::Shell,
            "mcp" => crate::security_policy::SandboxCapability::Mcp,
            "browser" => crate::security_policy::SandboxCapability::Browser,
            "webfetch" => crate::security_policy::SandboxCapability::Webfetch,
            "websearch" => crate::security_policy::SandboxCapability::Websearch,
            "container" => crate::security_policy::SandboxCapability::Container,
            "lsp" => crate::security_policy::SandboxCapability::Lsp,
            _ => return None,
        };
        policy.sandbox_modes.get(&capability).copied()
    });
    let sandbox = metadata_sandbox
        .map(str::to_owned)
        .or_else(|| selection.map(|item| item.mode.as_key().to_owned()));
    let network = metadata_network.map(str::to_owned).or_else(|| {
        selection.and_then(|item| item.network_scope).map(|scope| scope.as_key().to_owned())
    });
    let has_boundary = sandbox.is_some() || network.is_some();
    let mut line = format!("  policy:    {capability}");
    if let Some(sandbox) = &sandbox {
        line.push_str(&format!(" · sandbox {sandbox}"));
    }
    if let Some(network) = &network {
        line.push_str(&format!(" · network {network}"));
    }
    let destinations = permission_metadata_destinations(ask).or_else(|| {
        if capability != "shell" {
            return None;
        }
        ask.policy.as_ref().and_then(|policy| {
            (!policy.shell_egress.is_empty()).then(|| {
                policy
                    .shell_egress
                    .iter()
                    .map(|destination| {
                        format_destination(&destination.host, destination.port.into())
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        })
    });
    if let Some(destinations) = destinations {
        line.push_str(&format!(" · egress {destinations}"));
    }
    if !has_boundary {
        line.push_str(" · use /policy for the full session boundary");
    }
    line
}

fn permission_metadata_destinations(ask: &crate::tui::state::Ask) -> Option<String> {
    let metadata = permission_boundary_metadata(ask)?;
    let mut destinations = Vec::new();
    for key in ["session_egress_allowlist", "declared_network"] {
        let Some(value) = metadata.get(key) else { continue };
        if key == "declared_network" {
            if let Some(items) = value.get("destinations").and_then(serde_json::Value::as_array) {
                for item in items {
                    if let (Some(host), Some(port)) = (
                        item.get("host").and_then(serde_json::Value::as_str),
                        item.get("port").and_then(serde_json::Value::as_u64),
                    ) {
                        destinations.push(format_destination(host, port));
                    }
                }
            }
            continue;
        }
        if let Some(items) = value.as_array() {
            for item in items {
                if let (Some(host), Some(port)) = (
                    item.get("host").and_then(serde_json::Value::as_str),
                    item.get("port").and_then(serde_json::Value::as_u64),
                ) {
                    destinations.push(format_destination(host, port));
                }
            }
        }
    }
    if let Some(grants) = metadata.get("task_egress_grants").and_then(serde_json::Value::as_array) {
        for grant in grants {
            let Some(host) = grant.get("host").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if let Some(ports) = grant.get("ports").and_then(serde_json::Value::as_array) {
                for port in ports.iter().filter_map(serde_json::Value::as_u64) {
                    destinations.push(format_destination(host, port));
                }
            }
        }
    }
    destinations.sort();
    destinations.dedup();
    (!destinations.is_empty()).then(|| destinations.join(", "))
}

fn permission_boundary_metadata(ask: &crate::tui::state::Ask) -> Option<&serde_json::Value> {
    ask.metadata.as_ref().filter(|metadata| {
        metadata.get("schema").and_then(serde_json::Value::as_str)
            == Some(neurust_core::permission::PERMISSION_REQUEST_METADATA_SCHEMA)
    })
}

fn format_destination(host: &str, port: u64) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn permission_capability(ask: &crate::tui::state::Ask) -> Option<String> {
    permission_boundary_metadata(ask)
        .and_then(|metadata| metadata.get("capability"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| match ask.action.as_str() {
            "shell" | "command" | "check" => Some("shell".to_owned()),
            "read" | "write" | "edit" | "patch" | "glob" | "grep" => {
                Some("workspace_fs".to_owned())
            }
            "browser" => Some("browser".to_owned()),
            "webfetch" => Some("webfetch".to_owned()),
            "websearch" => Some("websearch".to_owned()),
            "mcp" | "mcp_tool" | "mcp_resource" | "mcp_prompt" => Some("mcp".to_owned()),
            "sandbox" | "container" => Some("container".to_owned()),
            "lsp" => Some("lsp".to_owned()),
            _ => None,
        })
}

fn draw_command_palette(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    // The same list `handle_palette_key` indexes. See `palette_matches`.
    let matches = command_palette_matches(&app.palette_filter);
    let popup = sized_popup(area, (matches.len() as u16 + 3).max(5), 12, 40);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title_style(Style::default().fg(palette.accent).add_modifier(Modifier::BOLD))
        .title(" command palette ")
        .title_bottom(Line::from(Span::styled(
            " ↑↓ move · Enter run · Esc close ",
            Style::default().fg(palette.muted).bg(palette.popup),
        )))
        .style(Style::default().bg(palette.popup));
    let inner = block.inner(popup);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(0)])
        .split(inner);

    let items: Vec<ListItem> = matches
        .iter()
        .enumerate()
        .map(|(index, (name, help))| {
            let selected = index == app.palette_index;
            ListItem::new(Line::from(vec![
                Span::styled(
                    if selected { "› " } else { "  " },
                    Style::default().fg(palette.accent),
                ),
                Span::styled(
                    name.to_string(),
                    Style::default()
                        .fg(if selected { palette.accent } else { palette.text })
                        .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                ),
                Span::styled(format!("  {help}"), Style::default().fg(palette.muted)),
            ]))
            .style(Style::default().bg(palette.popup))
        })
        .collect();

    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", Style::default().fg(palette.accent).bg(palette.popup)),
            Span::styled(
                app.palette_filter.clone(),
                Style::default().fg(palette.text).bg(palette.popup),
            ),
        ]))
        .style(Style::default().fg(palette.text).bg(palette.popup)),
        rows[0],
    );
    if !items.is_empty() && !rows[1].is_empty() {
        let mut state = ListState::default();
        state.select(Some(app.palette_index.min(items.len() - 1)));
        frame.render_stateful_widget(
            List::new(items)
                .style(Style::default().fg(palette.text).bg(palette.popup))
                .highlight_style(Style::default().bg(palette.picked).add_modifier(Modifier::BOLD)),
            rows[1],
            &mut state,
        );
    } else if rows[1].height > 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                " No matching commands",
                Style::default().fg(palette.muted).bg(palette.popup),
            ))
            .style(Style::default().fg(palette.muted).bg(palette.popup)),
            rows[1],
        );
    }
}

/// The command palette entries that survive `filter`.
///
/// One function, because the key handler and the renderer both need this list
/// and they disagreed: the handler filtered on the command *name* while the
/// renderer filtered on its *help text*. A filter matching only a description
/// then highlighted one row and ran another — `Enter` executed something other
/// than what the user was looking at, which is the worst class of bug a picker
/// can have.
///
/// Matches on both, case-insensitively. Descriptions are how a user remembers
/// a command they cannot name, so ignoring them would make the help text
/// decorative.
#[must_use]
pub fn command_palette_matches(filter: &str) -> Vec<(&'static str, &'static str)> {
    let needle = filter.trim().to_lowercase();
    palette_entries()
        .into_iter()
        .filter(|(name, help)| {
            needle.is_empty() || name.contains(&needle) || help.contains(&needle)
        })
        .collect()
}

/// Commands that actually do something. The previous palette advertised
/// `/delete`, `/export` and `/provider`, none of which existed.
#[must_use]
pub fn palette_entries() -> Vec<(&'static str, &'static str)> {
    vec![
        ("/new", "start a new session"),
        ("/interrupt", "stop the running turn"),
        ("/jobs", "watch a background command's output"),
        ("/skills", "name a skill to use it on the next message"),
        ("/plan", "ask the read-only planning agent, then track checklist progress"),
        ("/tasks", "manage persistent coding tasks, graphs, and the dashboard"),
        ("/schedule", "inspect scheduled AI tasks or reload tasks.toml"),
        ("/extensions", "install, inspect, or enable/disable extension bundles"),
        ("/delegations", "inspect, collect, stop, or dashboard delegated sessions"),
        (
            "/implement",
            "approve the saved plan and send its remaining steps to the implementation agent",
        ),
        ("/commands", "list the commands you have defined"),
        ("/sessions", "switch session; press / in the picker to filter by title, ID, or agent"),
        ("/open", "open a durable session directly by ID"),
        ("/tree", "browse sessions grouped by their fork lineage"),
        ("/search", "search message text and tool output across workspace sessions"),
        ("/check", "run a workspace check command through this session's shell policy"),
        ("/export", "write the current session transcript as Markdown or JSON"),
        ("/share", "write a redacted local HTML share artifact; use json for JSON"),
        ("/copy", "copy the latest assistant response to the system clipboard"),
        (
            "/voice",
            "show or change dictation/full voice mode; use the CLI for --verify diagnostics",
        ),
        ("/shell-egress", "view or set this session's interactive shell host:port allowlist"),
        ("/sandbox-mode", "view or set this session's sandbox mode per capability"),
        ("/policy", "show the session capability, network, and daemon policy summary"),
        ("/browser-network-mode", "set this session's browser network scope"),
        ("/rename", "rename this session"),
        ("/pin", "pin or unpin this session in the session list"),
        ("/fork", "copy this session and switch to the copy"),
        ("/checkpoint", "save tracked edits and untracked files as a workspace snapshot"),
        ("/checkpoints", "browse or apply a saved workspace snapshot"),
        ("/revert", "empty this session's transcript"),
        ("/undo", "take back the last revert"),
        ("/delete", "delete this session, after asking"),
        ("/compact", "summarise the transcript now"),
        (
            "/context",
            "estimate context, inspect the project manifest, previews, ignores, or instructions",
        ),
        ("/agents", "list and switch agents; create profiles and edit scoped permission rules"),
        ("/model", "switch models or manage saved /model profile aliases"),
        ("/models", "search catalog; refresh it or list configured local models"),
        ("/queue", "what is waiting to be said"),
        ("/stats", "show token categories, cache use, cost by model, and recent daily usage"),
        ("/diff", "read the last file this session changed"),
        (
            "/review",
            "review changes by turn, or run `/review agent` for a read-only subagent review",
        ),
        ("/mcp", "review MCP grants, revoke a saved grant, or reconnect a server"),
        ("/lsp", "show persistent language-server worker health"),
        ("/credentials", "manage ChatGPT Plan sign-in and scheduled-use consent"),
        ("/reload", "re-read config and reconnect MCP servers"),
        ("/theme", "cycle through the color themes"),
        ("/settings", "edit global or project configuration"),
        ("/prompts", "inspect and edit layered system and tool prompts"),
        ("/quit", "leave zij"),
    ]
}

fn draw_settings(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    runtime: Option<&crate::runtime::UiRuntime>,
    palette: &Palette,
) {
    let popup = sized_popup(area, 26, 10, 76);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .title(" Settings · config walk ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .style(Style::default().bg(palette.popup).fg(palette.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let area_name = match app.settings_area {
        crate::config_model::ConfigArea::System => "System (read-only)",
        crate::config_model::ConfigArea::Global => "User",
        crate::config_model::ConfigArea::Project => "Project",
    };
    let target = runtime
        .and_then(|r| {
            r.config_walk
                .lock()
                .ok()
                .map(|walk| walk.target_for(app.settings_area).display().to_string())
        })
        .unwrap_or_else(|| "config unavailable".into());
    let (model, agent) = runtime
        .and_then(|r| {
            r.config_walk.lock().ok().map(|walk| {
                (
                    walk.tree
                        .get("model")
                        .and_then(toml::Value::as_str)
                        .unwrap_or("(unset)")
                        .to_owned(),
                    walk.tree
                        .get("default_agent")
                        .and_then(toml::Value::as_str)
                        .unwrap_or("(unset)")
                        .to_owned(),
                )
            })
        })
        .unwrap_or_else(|| ("(unset)".into(), "(unset)".into()));
    let labels = [
        "Default model",
        "Default agent",
        "Theme",
        "Mouse capture",
        "Session sidebar",
        "Diff view",
        "Show reasoning",
        "Thinking expanded",
        "Animations",
        "Recent sessions",
        "Provider setup",
    ];
    let values = [
        model,
        agent,
        app.settings.theme.label().to_string(),
        on_off(app.settings.mouse).to_string(),
        (if app.settings.sidebar == crate::settings::Sidebar::Auto { "auto" } else { "hidden" })
            .to_string(),
        (match app.settings.diff_view {
            crate::settings::DiffView::Auto => "auto",
            crate::settings::DiffView::Unified => "unified",
            crate::settings::DiffView::Split => "split",
        })
        .to_string(),
        on_off(app.settings.show_thinking).to_string(),
        if app.settings.thinking_expanded { "expanded".into() } else { "collapsed".into() },
        on_off(app.settings.animations).to_string(),
        app.settings.sessions.to_string(),
        runtime
            .and_then(|runtime| {
                runtime.config_walk.lock().ok().map(|walk| {
                    walk.tree
                        .get("provider")
                        .and_then(toml::Value::as_table)
                        .map_or(0, toml::map::Map::len)
                        .to_string()
                        + " configured"
                })
            })
            .unwrap_or_else(|| "manage keys and endpoints".into()),
    ];
    let keys = [
        "model",
        "default_agent",
        "extensions.zij.tui.theme_mode",
        "extensions.zij.tui.mouse",
        "extensions.zij.tui.sidebar",
        "extensions.zij.tui.diff_view",
        "extensions.zij.tui.show_thinking",
        "extensions.zij.tui.thinking_expanded",
        "extensions.zij.tui.animations",
        "extensions.zij.tui.sessions",
        "provider",
    ];
    let items: Vec<ListItem> = labels
        .iter()
        .zip(values.iter())
        .zip(keys.iter())
        .enumerate()
        .map(|(index, ((label, value), key))| {
            let source = runtime
                .and_then(|r| {
                    r.config_walk
                        .lock()
                        .ok()
                        .and_then(|walk| walk.source_for(key).map(|p| p.display().to_string()))
                })
                .unwrap_or_else(|| "default".into());
            let marker = if index == app.settings_index { "›" } else { " " };
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{marker} {label:<20}"),
                    Style::default()
                        .fg(if index == app.settings_index { palette.accent } else { palette.text })
                        .add_modifier(if index == app.settings_index {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(format!("{value:<12}"), Style::default().fg(palette.ok)),
                Span::styled(source.to_string(), Style::default().fg(palette.muted)),
            ]))
        })
        .collect();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(12),
            Constraint::Min(2),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(format!("Area: {area_name}  ·  target config path (←/→ to scroll)"))
            .style(Style::default().fg(palette.text)),
        chunks[0],
    );
    let max_path_scroll = target.chars().count().saturating_sub(chunks[1].width as usize);
    frame.render_widget(
        Paragraph::new(target).style(Style::default().fg(palette.muted)).scroll((
            0,
            app.settings_path_scroll.min(max_path_scroll).min(u16::MAX as usize) as u16,
        )),
        chunks[1],
    );
    frame.render_widget(
        List::new(items).style(Style::default().bg(palette.popup).fg(palette.text)),
        chunks[2],
    );
    let help = if let Some(input) = &app.settings_input {
        format!("Value: {input} · Enter save · Esc cancel")
    } else if app.settings_notice.is_empty() {
        "↑↓ select · Enter edit · ←→ path · Tab scope · Esc close".to_string()
    } else {
        app.settings_notice.clone()
    };
    frame.render_widget(
        Paragraph::new(help)
            .style(Style::default().fg(if app.settings_notice.starts_with("Saved") {
                palette.ok
            } else {
                palette.muted
            }))
            .wrap(Wrap { trim: true }),
        chunks[3],
    );
}

fn draw_prompts(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let popup = sized_popup(area, area.height.saturating_sub(2), 8, area.width.saturating_sub(6));
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .title(" Prompts · effective layers ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .style(Style::default().bg(palette.popup).fg(palette.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(30), Constraint::Min(40)])
        .split(inner);

    let keys = app.prompt_editor_keys();
    let items = keys
        .iter()
        .enumerate()
        .map(|(index, key)| {
            let marker = if index == app.prompts_index { "›" } else { " " };
            let label = if key == "system_overlay" {
                "system overlay".to_string()
            } else {
                key.strip_prefix("tool_overlays.").unwrap_or(key).to_string()
            };
            let source = ["administrator", "host", "user", "workspace"]
                .iter()
                .find(|layer| app.prompt_editor_layer_value(layer, key).is_some())
                .copied()
                .unwrap_or("default");
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{marker} {label}"),
                    Style::default()
                        .fg(if index == app.prompts_index { palette.accent } else { palette.text })
                        .add_modifier(if index == app.prompts_index {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(format!("  {source}"), Style::default().fg(palette.muted)),
            ]))
        })
        .collect::<Vec<_>>();
    let list_block = Block::default().title(" Keys ").borders(Borders::RIGHT);
    frame.render_widget(List::new(items).block(list_block), columns[0]);

    let key = app.prompt_editor_selected_key().unwrap_or_else(|| "(none)".into());
    let scope = match app.prompts_area {
        crate::config_model::ConfigArea::Global => "user",
        crate::config_model::ConfigArea::Project => "workspace",
        crate::config_model::ConfigArea::System => "administrator",
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(key.clone(), Style::default().fg(palette.accent).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  edit scope: {scope}"), Style::default().fg(palette.muted)),
    ])];
    if let Some(input) = &app.prompts_input {
        lines.push(Line::from(Span::styled("Editing", Style::default().fg(palette.warn))));
        lines.extend(input.lines().map(|line| Line::from(format!("> {line}"))));
    } else if app.prompts_diff {
        lines.push(Line::from(Span::styled("Layer diff", Style::default().fg(palette.ok))));
        for layer in ["administrator", "host", "user", "workspace"] {
            let immutable = matches!(layer, "administrator" | "host");
            let label = if immutable { format!("{layer} · read-only") } else { layer.into() };
            lines.push(Line::from(Span::styled(
                label,
                Style::default().fg(if immutable { palette.warn } else { palette.muted }),
            )));
            let value =
                app.prompt_editor_layer_value(layer, &key).unwrap_or_else(|| "(unset)".into());
            let effective = app.prompt_editor_effective(&key).unwrap_or_default();
            let differs = value != effective;
            for line in value.lines() {
                lines.push(Line::from(Span::styled(
                    format!("{} {line}", if differs { "+" } else { " " }),
                    Style::default().fg(if immutable {
                        palette.muted
                    } else if differs {
                        palette.ok
                    } else {
                        palette.text
                    }),
                )));
            }
            if differs {
                for line in effective.lines() {
                    lines.push(Line::from(Span::styled(
                        format!("- {line}"),
                        Style::default().fg(palette.warn),
                    )));
                }
            }
        }
        lines.push(Line::from(Span::styled("effective", Style::default().fg(palette.accent))));
        for line in app.prompt_editor_effective(&key).unwrap_or_else(|| "(default)".into()).lines()
        {
            lines.push(Line::from(format!("  {line}")));
        }
    } else {
        lines.push(Line::from(Span::styled("Effective value", Style::default().fg(palette.ok))));
        for line in app.prompt_editor_effective(&key).unwrap_or_else(|| "(default)".into()).lines()
        {
            lines.push(Line::from(format!("  {line}")));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Immutable layers",
            Style::default().fg(palette.warn).add_modifier(Modifier::BOLD),
        )));
        for layer in ["administrator", "host"] {
            let value =
                app.prompt_editor_layer_value(layer, &key).unwrap_or_else(|| "(unset)".into());
            lines.push(Line::from(format!("{layer} · read-only: {}", summarize_prompt(&value))));
        }
    }
    if let Some(notice) = (!app.prompts_notice.is_empty()).then_some(app.prompts_notice.as_str()) {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(notice, Style::default().fg(palette.muted))));
    }
    let help = if app.prompts_input.is_some() {
        "Enter save · Esc cancel"
    } else {
        "↑↓ select · u user · w workspace · e edit · r reset · d diff · Tab switch scope · Esc close"
    };
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(help, Style::default().fg(palette.muted))));
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::default().title(" Detail ").borders(Borders::LEFT))
            .wrap(Wrap { trim: false }),
        columns[1],
    );
}

fn summarize_prompt(value: &str) -> String {
    let first = value.lines().next().unwrap_or_default();
    if first.chars().count() > 56 {
        format!("{}…", first.chars().take(55).collect::<String>())
    } else {
        first.to_string()
    }
}

fn draw_provider_setup(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    runtime: Option<&crate::runtime::UiRuntime>,
    palette: &Palette,
) {
    use crate::tui::providers::FIELDS;

    let setup = &app.provider_setup;
    let scope = match app.settings_area {
        crate::config_model::ConfigArea::System => "System config (read-only)",
        crate::config_model::ConfigArea::Global => "User config",
        crate::config_model::ConfigArea::Project => "Project config",
    };
    let popup = sized_popup(area, 28, 14, 92);
    frame.render_widget(Clear, popup);
    let title = if setup.form {
        format!(" Provider setup · {scope} ")
    } else {
        format!(" Add or edit a provider · {scope} ")
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .style(Style::default().bg(palette.popup).fg(palette.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(8), Constraint::Length(3)])
        .split(inner);
    let path = runtime
        .and_then(|runtime| {
            runtime
                .config_walk
                .lock()
                .ok()
                .map(|walk| walk.target_for(app.settings_area).display().to_string())
        })
        .unwrap_or_else(|| "config path unavailable".into());
    frame.render_widget(
        Paragraph::new(format!("{scope} · {path}")).style(Style::default().fg(palette.muted)),
        chunks[0],
    );

    if setup.form {
        let items = FIELDS
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let selected = index == setup.field;
                let value = if index == FIELDS.len() - 1 {
                    "write provider to config".to_string()
                } else if matches!(index, 4 | 5) {
                    let count = if selected && setup.input.is_some() {
                        setup.input.as_ref().map_or(0, |input| input.chars().count())
                    } else {
                        setup.draft.field(index).chars().count()
                    };
                    if count == 0 { "(none)".into() } else { "•".repeat(count) }
                } else if selected && setup.input.is_some() {
                    setup.input.clone().unwrap_or_default()
                } else {
                    setup.draft.field(index).to_string()
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!("{} {:<22}", if selected { "›" } else { " " }, label),
                        Style::default()
                            .fg(if selected { palette.accent } else { palette.text })
                            .add_modifier(if selected {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled(value, Style::default().fg(palette.ok)),
                ]))
            })
            .collect::<Vec<_>>();
        let mut state = ListState::default();
        state.select(Some(setup.field.min(items.len().saturating_sub(1))));
        frame.render_stateful_widget(
            List::new(items).style(Style::default().bg(palette.popup).fg(palette.text)),
            chunks[1],
            &mut state,
        );
        frame.render_widget(
            Paragraph::new(setup.notice.clone())
                .style(Style::default().fg(palette.muted))
                .wrap(Wrap { trim: true }),
            chunks[2],
        );
    } else {
        let (config, scoped_config) = runtime
            .and_then(|runtime| {
                runtime.config_walk.lock().ok().map(|walk| {
                    let target = walk.target_for(app.settings_area);
                    let scoped = walk
                        .layers
                        .iter()
                        .find(|layer| layer.path == target)
                        .map(|layer| crate::config_model::toml_json_value(&layer.values))
                        .unwrap_or(serde_json::Value::Null);
                    (crate::config_model::toml_json_value(&walk.tree), scoped)
                })
            })
            .unwrap_or((serde_json::Value::Null, serde_json::Value::Null));
        let choices = crate::tui::providers::choices(&config, &scoped_config);
        let items = choices
            .iter()
            .enumerate()
            .map(|(index, (_, label))| {
                let selected = index == setup.index;
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if selected { "› " } else { "  " },
                        Style::default().fg(palette.accent),
                    ),
                    Span::styled(
                        label.clone(),
                        Style::default().fg(if selected { palette.text } else { palette.muted }),
                    ),
                ]))
            })
            .collect::<Vec<_>>();
        let mut state = ListState::default();
        state.select(Some(setup.index.min(items.len().saturating_sub(1))));
        frame.render_stateful_widget(
            List::new(items).style(Style::default().bg(palette.popup).fg(palette.text)),
            chunks[1],
            &mut state,
        );
        frame.render_widget(
            Paragraph::new(if setup.notice.is_empty() {
                "↑/↓ choose · Enter configure · Esc return to settings"
            } else {
                setup.notice.as_str()
            })
            .style(Style::default().fg(palette.muted)),
            chunks[2],
        );
    }
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

fn draw_config_recovery(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let popup = sized_popup(area, 10, 8, 68);
    frame.render_widget(Clear, popup);
    let (path, key) = app
        .pending_config_edit
        .as_ref()
        .map(|edit| (edit.path.display().to_string(), edit.key.as_str()))
        .unwrap_or_else(|| ("unknown config file".into(), "unknown key"));
    let lines = vec![
        Line::from(Span::styled(
            "The selected config file disappeared",
            Style::default().fg(palette.warn).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::raw("")),
        Line::from(path),
        Line::from(format!(
            "The startup copy is available. Restore it and apply the requested change to `{key}`?"
        )),
        Line::from(Span::raw("")),
        Line::from(vec![
            Span::styled(" y ", Style::default().fg(palette.accent).add_modifier(Modifier::BOLD)),
            Span::raw("restore and save    "),
            Span::styled(" n ", Style::default().fg(palette.muted).add_modifier(Modifier::BOLD)),
            Span::raw("cancel"),
        ]),
        Line::from(Span::styled(app.settings_notice.clone(), Style::default().fg(palette.muted))),
    ];
    let block = Block::default()
        .title(" Restore config? ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .style(Style::default().bg(palette.popup).fg(palette.text));
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), popup);
}

fn short(id: &str) -> String {
    if id.len() > 12 { format!("{}…", &id[..12]) } else { id.to_string() }
}

#[cfg(test)]
mod permission_policy_tests {
    use super::permission_policy_line;
    use crate::security_policy::{SandboxCapability, SandboxMode, SandboxSelection};
    use crate::tui::state::{Ask, SessionPolicySnapshot};
    use std::collections::BTreeMap;

    #[test]
    fn permission_popup_uses_cached_session_policy_when_event_has_no_metadata() {
        let mut modes = BTreeMap::new();
        modes.insert(
            SandboxCapability::Shell,
            SandboxSelection { mode: SandboxMode::Minimal, ..SandboxSelection::default() },
        );
        let ask = Ask {
            id: "ask".into(),
            action: "shell".into(),
            resources: vec!["echo hi".into()],
            message: None,
            source: None,
            metadata: None,
            policy: Some(SessionPolicySnapshot {
                sandbox_modes: modes,
                shell_egress: vec![neurust_core::tool::NetworkDestination {
                    host: "example.test".into(),
                    port: 443,
                }],
            }),
        };
        assert_eq!(
            permission_policy_line(&ask, Some("shell"), None, None),
            "  policy:    shell · sandbox minimal · egress example.test:443"
        );
    }

    #[test]
    fn permission_popup_prefers_authoritative_boundary_metadata() {
        let ask = Ask {
            id: "ask".into(),
            action: "shell".into(),
            resources: vec!["git status".into()],
            message: None,
            source: None,
            metadata: Some(serde_json::json!({
                "schema": neurust_core::permission::PERMISSION_REQUEST_METADATA_SCHEMA,
                "capability": "shell",
                "sandbox_mode": "secure",
                "network_scope": "brokered_destinations",
                "session_egress_allowlist": [{"host": "example.test", "port": 443}],
                "policy_generation": 7
            })),
            policy: None,
        };
        assert_eq!(
            permission_policy_line(
                &ask,
                Some("shell"),
                Some("secure"),
                Some("brokered_destinations")
            ),
            "  policy:    shell · sandbox secure · network brokered_destinations · egress example.test:443"
        );
    }

    #[test]
    fn permission_popup_ignores_unversioned_boundary_metadata() {
        let ask = Ask {
            id: "ask".into(),
            action: "shell".into(),
            resources: vec!["echo hi".into()],
            message: None,
            source: None,
            metadata: Some(serde_json::json!({
                "capability": "browser",
                "sandbox_mode": "off",
                "network_scope": "unrestricted"
            })),
            policy: None,
        };
        assert!(super::permission_boundary_metadata(&ask).is_none());
        assert_eq!(super::permission_capability(&ask).as_deref(), Some("shell"));
    }
}
