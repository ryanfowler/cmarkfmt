//! Renders tables.

use std::ops::Range;

use pulldown_cmark::Alignment;

use crate::output::Output;

/// The narrowest column that can hold each delimiter, for example `:-:`.
const MIN_WIDTH: usize = 3;

/// Padding can make a table much larger than its content. For example, one long
/// cell adds padding to all rows. The formatter does not align a table if the
/// padding is more than this number of bytes and also more than
/// `MAX_PADDING_RATIO` times the content.
const MAX_PADDING: usize = 64 * 1024;
const MAX_PADDING_RATIO: usize = 8;

/// Flat storage for rendered table cells and their precomputed display widths.
pub(crate) struct TableBuf {
    /// Concatenated Markdown for all cells.
    pub(crate) content: Output,
    /// The byte range in `content.text` and the display width of each cell,
    /// row-major.
    pub(crate) cells: Vec<(Range<usize>, usize)>,
    /// Start index in `cells` for each row, with a trailing sentinel `cells.len()`.
    pub(crate) row_offsets: Vec<usize>,
}

/// Renders a table into `output`. The first row in `table` is the header.
pub(crate) fn render_into(output: &mut Output, alignments: &[Alignment], table: &TableBuf) {
    let widths = column_widths(alignments.len(), table);
    let num_rows = table.row_offsets.len().saturating_sub(1);
    for row_idx in 0..num_rows {
        if row_idx > 0 {
            output.new_line();
        }
        output.text.push('|');
        let start = table.row_offsets[row_idx];
        let end = table.row_offsets[row_idx + 1];
        for (column, (range, cell_width)) in table.cells[start..end].iter().enumerate() {
            let width = widths.get(column).copied().unwrap_or(0);
            let padding = width.saturating_sub(*cell_width);
            output.text.push(' ');
            output.text.push_str(&table.content.text[range.clone()]);
            for _ in 0..padding {
                output.text.push(' ');
            }
            output.text.push_str(" |");
        }
        if row_idx == 0 {
            output.new_line();
            output.text.push('|');
            for (alignment, &width) in alignments.iter().zip(&widths) {
                let (left, right) = match alignment {
                    Alignment::None => ('-', '-'),
                    Alignment::Left => (':', '-'),
                    Alignment::Center => (':', ':'),
                    Alignment::Right => ('-', ':'),
                };
                output.text.push(' ');
                output.text.push(left);
                for _ in 0..(width - 2) {
                    output.text.push('-');
                }
                output.text.push(right);
                output.text.push_str(" |");
            }
        }
    }
}

fn column_widths(columns: usize, table: &TableBuf) -> Vec<usize> {
    let mut widths = vec![MIN_WIDTH; columns];
    let mut content = 0;
    let num_rows = table.row_offsets.len().saturating_sub(1);
    for row_idx in 0..num_rows {
        let start = table.row_offsets[row_idx];
        let end = table.row_offsets[row_idx + 1];
        for (column, (range, cell_width)) in table.cells[start..end].iter().enumerate() {
            content += (range.end - range.start) + MIN_WIDTH;
            if let Some(width) = widths.get_mut(column) {
                *width = (*cell_width).max(*width);
            }
        }
    }
    let aligned = widths.iter().sum::<usize>().saturating_mul(num_rows);
    if aligned > MAX_PADDING && aligned / MAX_PADDING_RATIO > content {
        widths.fill(MIN_WIDTH);
    }
    widths
}
