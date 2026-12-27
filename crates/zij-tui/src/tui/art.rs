//! Cell-native Zij wordmark and wave artwork used by the home screen.

use crate::theme::Theme;
use ratatui::style::Color;
use ratatui::text::{Line, Span};
use serde::Deserialize;

#[derive(Deserialize)]
struct Artwork {
    colors: Colors,
    wordmark: Vec<String>,
    waves: Vec<Wave>,
}

#[derive(Deserialize)]
struct Colors {
    dark: Vec<String>,
    light: Vec<String>,
}

#[derive(Deserialize)]
struct Wave {
    cols: usize,
    rows: usize,
    text: Vec<String>,
    fg: Vec<String>,
    bg: Vec<String>,
}

fn artwork() -> &'static Artwork {
    static ART: std::sync::OnceLock<Artwork> = std::sync::OnceLock::new();
    ART.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/wave.json"))
            .expect("bundled Zij home artwork is valid JSON")
    })
}

fn light_theme(theme: Theme) -> bool {
    matches!(theme, Theme::Light | Theme::AyuLight | Theme::GruvboxLight | Theme::SolarizedLight)
}

fn color(hex: &str) -> Color {
    let value = u32::from_str_radix(hex, 16).unwrap_or(0);
    Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

pub fn wordmark(theme: Theme) -> Vec<Line<'static>> {
    let palette = if light_theme(theme) { &artwork().colors.light } else { &artwork().colors.dark };
    artwork()
        .wordmark
        .iter()
        .map(|row| {
            let cells: Vec<char> = row.chars().take(30).collect();
            let left: String = cells.iter().take(26).collect();
            let right: String = cells.iter().skip(26).collect();
            Line::from(vec![
                Span::styled(left, ratatui::style::Style::default().fg(color(&palette[9]))),
                Span::styled(right, ratatui::style::Style::default().fg(color(&palette[7]))),
            ])
        })
        .collect()
}

/// The largest baked wave that fits the reserved home-screen art rectangle.
pub fn wave(theme: Theme, max_width: usize, max_height: usize) -> Option<Vec<Line<'static>>> {
    let ramp = if light_theme(theme) { &artwork().colors.light } else { &artwork().colors.dark };
    let source = artwork()
        .waves
        .iter()
        .filter(|wave| wave.cols <= max_width && wave.rows <= max_height)
        .max_by_key(|wave| (wave.cols * wave.rows, wave.cols))?;
    Some(
        (0..source.rows)
            .map(|row| {
                let glyphs: Vec<char> = source.text[row].chars().collect();
                let foreground: Vec<char> = source.fg[row].chars().collect();
                let background: Vec<char> = source.bg[row].chars().collect();
                let spans = glyphs
                    .iter()
                    .enumerate()
                    .filter_map(|(column, glyph)| {
                        if *glyph == ' ' {
                            return None;
                        }
                        let fg =
                            foreground.get(column).and_then(|code| code.to_digit(16)).unwrap_or(0)
                                as usize;
                        let bg =
                            background.get(column).and_then(|code| code.to_digit(16)).unwrap_or(0)
                                as usize;
                        Some(Span::styled(
                            glyph.to_string(),
                            ratatui::style::Style::default()
                                .fg(color(ramp.get(fg).map(String::as_str).unwrap_or("000000")))
                                .bg(color(ramp.get(bg).map(String::as_str).unwrap_or("000000"))),
                        ))
                    })
                    .collect::<Vec<_>>();
                Line::from(spans)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::{wave, wordmark};
    use crate::theme::Theme;

    #[test]
    fn bundled_art_scales_to_the_available_terminal_cells() {
        assert_eq!(wordmark(Theme::Dark).len(), 7);
        assert!(wave(Theme::Dark, 104, 30).is_some());
        assert!(wave(Theme::Dark, 20, 5).is_none());
        assert!(wave(Theme::Light, 21, 6).is_some());
    }
}
