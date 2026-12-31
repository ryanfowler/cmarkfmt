//! Renders tables.

use pulldown_cmark::Alignment;
use unicode_width::UnicodeWidthStr;

/// The narrowest column that can hold each delimiter, for example `:-:`.
const MIN_WIDTH: usize = 3;

/// Padding can make a table much larger than its content. For example, one long
/// cell adds padding to all rows. The formatter does not align a table if the
/// padding is more than this number of bytes and also more than
/// `MAX_PADDING_RATIO` times the content.
const MAX_PADDING: usize = 64 * 1024;
const MAX_PADDING_RATIO: usize = 8;

/// Renders a table. `rows` contains Markdown, and the first row is the header.
pub(crate) fn render(alignments: &[Alignment], rows: &[Vec<String>]) -> String {
    let widths = column_widths(alignments.len(), rows);
    let mut output = String::new();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            output.push('\n');
        }
        output.push('|');
        for (column, cell) in row.iter().enumerate() {
            let width = widths.get(column).copied().unwrap_or(0);
            let padding = width.saturating_sub(cell.width());
            output.push(' ');
            output.push_str(cell);
            output.push_str(&" ".repeat(padding));
            output.push_str(" |");
        }
        if index == 0 {
            output.push_str("\n|");
            for (alignment, width) in alignments.iter().zip(&widths) {
                let (left, right) = match alignment {
                    Alignment::None => ("-", "-"),
                    Alignment::Left => (":", "-"),
                    Alignment::Center => (":", ":"),
                    Alignment::Right => ("-", ":"),
                };
                output.push_str(&format!(" {left}{}{right} |", "-".repeat(width - 2)));
            }
        }
    }
    output
}

fn column_widths(columns: usize, rows: &[Vec<String>]) -> Vec<usize> {
    let mut widths = vec![MIN_WIDTH; columns];
    let mut content = 0;
    for row in rows {
        for (column, cell) in row.iter().enumerate() {
            content += cell.len() + MIN_WIDTH;
            if let Some(width) = widths.get_mut(column) {
                *width = cell.width().max(*width);
            }
        }
    }
    let aligned = widths.iter().sum::<usize>().saturating_mul(rows.len());
    if aligned > MAX_PADDING && aligned / MAX_PADDING_RATIO > content {
        widths.fill(MIN_WIDTH);
    }
    widths
}
