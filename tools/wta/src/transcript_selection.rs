// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct WorkStats {
    pub(crate) source_bytes: usize,
    pub(crate) wrap_bytes: usize,
    pub(crate) style_scans: usize,
    pub(crate) rendered_rows: usize,
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct RetainedLayout {
    pub(crate) blocks: usize,
    pub(crate) rows: usize,
    pub(crate) row_capacity_bytes: usize,
    pub(crate) canonical_capacity_bytes: usize,
    pub(crate) span_capacity_bytes: usize,
    pub(crate) gutter_capacity_bytes: usize,
}

#[cfg(test)]
thread_local! {
    static WORK: std::cell::Cell<WorkStats> = const {
        std::cell::Cell::new(WorkStats { source_bytes: 0, wrap_bytes: 0, style_scans: 0, rendered_rows: 0 })
    };
}

#[cfg(test)]
pub(crate) fn take_work() -> WorkStats {
    WORK.with(|work| work.replace(WorkStats::default()))
}

pub(crate) struct ProseRow<'a> {
    pub(crate) text: Cow<'a, str>,
    pub(crate) source: Option<Range<usize>>,
    pub(crate) first: bool,
}

#[derive(Clone)]
pub(crate) struct LineSource {
    pub(crate) source: Option<Arc<str>>,
    pub(crate) range: Option<Range<usize>>,
    pub(crate) gutter: usize,
    pub(crate) field: Option<DisplayField>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayField {
    Command,
    Query,
    Output,
    Details,
}

pub(crate) fn prose_rows(
    text: &str,
    body_width: usize,
    preserve_empty: bool,
    trim_end: bool,
) -> (&str, Vec<ProseRow<'_>>) {
    #[cfg(test)]
    WORK.with(|work| {
        work.update(|mut stats| {
            stats.wrap_bytes += text.len();
            stats
        })
    });
    let text = if preserve_empty {
        text
    } else {
        text.trim_start_matches('\n')
    };
    let text = if trim_end {
        text.trim_end_matches(['\r', '\n'])
    } else {
        text
    };
    let mut rows = Vec::new();
    let mut first = true;
    let mut paragraph_start = 0;
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            if preserve_empty || !first {
                rows.push(ProseRow {
                    text: Cow::Borrowed(""),
                    source: Some(paragraph_start..paragraph_start),
                    first: first && preserve_empty,
                });
                first = false;
            }
        } else {
            let mut consumed = Some(0);
            for piece in textwrap::wrap(paragraph, body_width.max(1)) {
                let source = consumed.and_then(|from| {
                    paragraph[from..].find(piece.as_ref()).map(|offset| {
                        let start = from + offset;
                        start..start + piece.len()
                    })
                });
                consumed = source.as_ref().map(|range| range.end);
                rows.push(ProseRow {
                    text: piece,
                    source: source
                        .map(|range| paragraph_start + range.start..paragraph_start + range.end),
                    first,
                });
                first = false;
            }
        }
        paragraph_start += paragraph.len() + 1;
    }
    (text, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round2_marker_preserves_semantic_field_and_body_ranges() {
        let body = "a\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}a";
        let mut block = Block::lines(vec![Line::raw("HEADER")], 80).unwrap();
        block
            .append_mapped(body, vec![(0, Cow::Borrowed(body))], "", Style::default())
            .unwrap();
        block
            .fields
            .push((DisplayField::Output, block.source_body.clone().unwrap()));
        let mut block = Arc::new(block);
        Block::append_marker(&mut block, "(canceled)", 80).unwrap();
        assert_eq!(block.text.get(block.fields[0].1.clone()), Some(body));
        assert_eq!(
            block.text.get(block.source_body.clone().unwrap()),
            Some(body)
        );
    }

    #[test]
    fn round2_filtered_rows_map_back_to_the_original_source() {
        let source = "left\tright";
        let plain = Block::lines(vec![Line::raw(source)], 40).unwrap();
        assert_eq!(plain.position(0, 4), 5..6);
        let mapped = Block::mapped_lines(
            vec![Line::raw(format!("> {source}"))],
            vec![(
                0,
                LineSource {
                    source: Some(Arc::from(source)),
                    range: Some(0..source.len()),
                    gutter: 2,
                    field: Some(DisplayField::Output),
                },
            )],
            40,
        )
        .unwrap();
        assert_eq!(mapped.position(0, 6), 5..6);
        assert_eq!(mapped.text, source);
    }

    #[test]
    fn round2_prose_rows_match_the_final_display_projection() {
        use ratatui::widgets::{Paragraph, Wrap};
        let source = "\x1b[31mred\x1b[0m next words";
        let width = 10;
        let lines = prose_rows(source, width - 2, false, true)
            .1
            .into_iter()
            .map(|row| {
                Line::raw(format!(
                    "{}{}",
                    if row.first { "● " } else { "  " },
                    row.text
                ))
            })
            .collect::<Vec<_>>();
        let height = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .line_count(width as u16);
        let block = Block::prefixed(
            source,
            "● ",
            Style::default(),
            Style::default(),
            width,
            false,
            false,
        )
        .unwrap();
        assert_eq!(block.rows.len(), height);
        for line in block.display_rows() {
            assert_eq!(
                Paragraph::new(line)
                    .wrap(Wrap { trim: false })
                    .line_count(width as u16),
                1
            );
        }
    }

    fn control_text_document() -> Arc<Document> {
        let text = "a\t\u{e9}\u{7}\u{1f600}";
        let block = Block::prose(
            text,
            vec![ProseRow {
                text: Cow::Borrowed(text),
                source: Some(0..text.len()),
                first: true,
            }],
            "",
            (Style::default(), Style::default()),
            20,
            false,
            false,
        )
        .unwrap();
        Arc::new(Document::new(vec![Arc::new(block)]))
    }

    #[test]
    fn selected_text_filters_hidden_controls_between_visible_graphemes() {
        let document = control_text_document();
        let area = Rect::new(0, 0, 20, 1);
        for (start, end) in [((0, 0), (2, 0)), ((2, 0), (0, 0))] {
            let mut selection =
                Selection::new(document.clone(), area, 0, start.0, start.1).unwrap();
            selection.select_cells(start, end);
            assert_eq!(
                selection.selected_text().as_deref(),
                Some("a\t\u{e9}\u{1f600}")
            );
        }
    }

    #[test]
    fn selected_text_filters_hidden_controls_across_blocks_without_losing_whitespace_or_unicode() {
        let blocks = [
            "START\t\u{7}\u{1b}[31m\u{7f}\r\nline e\u{301}",
            "next\u{0}\u{9b} \u{1f469}\u{200d}\u{1f4bb}\nEND",
        ]
        .into_iter()
        .map(|text| {
            Arc::new(
                Block::prefixed(
                    text,
                    "",
                    Style::default(),
                    Style::default(),
                    60,
                    false,
                    true,
                )
                .unwrap(),
            )
        })
        .collect();
        let document = Arc::new(Document::new(blocks));
        let area = Rect::new(0, 0, 60, document.height() as u16);
        let first = (0, 0);
        let last = (2, area.height - 1);
        for (start, end) in [(first, last), (last, first)] {
            let mut selection =
                Selection::new(document.clone(), area, 0, start.0, start.1).unwrap();
            selection.select_cells(start, end);
            assert_eq!(
                selection.selected_text().as_deref(),
                Some("START\t[31m\r\nline e\u{301}\r\nnext \u{1f469}\u{200d}\u{1f4bb}\r\nEND")
            );
        }
    }

    #[test]
    fn review_control_graphemes_keep_original_offsets_when_copying() {
        let document = control_text_document();
        let area = Rect::new(0, 0, 20, 1);
        for (column, expected) in [(1, "\u{e9}"), (2, "\u{1f600}")] {
            let mut selection = Selection::new(document.clone(), area, 0, column, 0).unwrap();
            selection.select_cells((column, 0), (column, 0));
            let range = &selection.anchor.text;
            assert!(document.blocks[0].text.is_char_boundary(range.start));
            assert!(document.blocks[0].text.is_char_boundary(range.end));
            assert_eq!(selection.selected_text().as_deref(), Some(expected));
        }
    }

    #[test]
    fn review_control_graphemes_keep_original_offsets_when_highlighting() {
        let document = control_text_document();
        let area = Rect::new(0, 0, 20, 1);
        let mut selection = Selection::new(document, area, 0, 0, 0).unwrap();
        selection.anchor.text = 2..4;
        selection.focus.text = 2..4;
        selection.moved = true;
        let mut buffer = Buffer::empty(area);
        selection.render(&mut buffer);
        let highlighted = (0..area.width)
            .filter(|column| buffer[(*column, 0)].modifier.contains(Modifier::REVERSED))
            .collect::<Vec<_>>();
        assert_eq!(highlighted, vec![1]);
    }

    #[test]
    #[ignore = "manual exact-wrap paging feasibility profile; run with --ignored --nocapture"]
    fn live_selection_exact_optimal_fit_page_profile() {
        const PAGE_ROWS: usize = 53;
        let prefix = "iiiiiiiii ggggggg ccc ccc dddd selected";
        let complete = format!("{prefix} hhhhhhhh dddd hhhhhhhh bb ccc");
        let local = textwrap::wrap(prefix, 22);
        let whole = textwrap::wrap(&complete, 22);
        assert_ne!(
            local[0], whole[0],
            "independently wrapping a partial paragraph must not be mistaken for exact paging",
        );
        println!(
            "LOCAL_PAGE_PROTOTYPE width=22 local_first={:?} exact_first={:?} identical=false not_a_production_pager=true",
            local[0], whole[0],
        );
        for words in [1024, 2048, 4096] {
            let source = (0..words)
                .map(|index| format!("word-{index:04}"))
                .collect::<Vec<_>>()
                .join(" ");
            let expected = textwrap::wrap(&source, 76);
            for start in [
                0,
                expected.len() / 2,
                expected.len().saturating_sub(PAGE_ROWS),
            ] {
                let started = std::time::Instant::now();
                let (_, rows) = prose_rows(&source, 76, false, true);
                let scratch_rows = rows.len();
                let scratch_capacity_bytes = rows.capacity() * std::mem::size_of::<ProseRow<'_>>();
                let page: Vec<_> = rows
                    .into_iter()
                    .skip(start)
                    .take(PAGE_ROWS)
                    .map(|row| row.text.into_owned())
                    .collect();
                let miss_us = started.elapsed().as_micros();
                assert!(page.len() <= PAGE_ROWS);
                assert_eq!(
                    page.iter().map(String::as_str).collect::<Vec<_>>(),
                    expected
                        .iter()
                        .skip(start)
                        .take(PAGE_ROWS)
                        .map(|row| row.as_ref())
                        .collect::<Vec<_>>()
                );
                println!("EXACT_PAGE_PROTOTYPE words={words} start={start} retained_rows={} scratch_rows={scratch_rows} scratch_capacity_bytes={scratch_capacity_bytes} miss_us={miss_us} strategy=whole-paragraph-recompute not_a_production_pager=true", page.len());
            }
        }
    }
    use ratatui::style::Color;

    #[test]
    fn selection_only_visits_visible_styles_in_a_huge_single_block() {
        let line = Line::from(
            (0..50_000)
                .map(|index| {
                    Span::styled(
                        "word ",
                        Style::default().fg(if index % 2 == 0 {
                            Color::Red
                        } else {
                            Color::Blue
                        }),
                    )
                })
                .collect::<Vec<_>>(),
        );
        let block = Arc::new(Block::lines(vec![line], 80).unwrap());
        let document = Arc::new(Document::new(vec![block]));
        let area = Rect::new(0, 0, 80, 10);
        let selection = Selection::new(document, area, 0, 0, 0).unwrap();
        let mut buffer = Buffer::empty(area);
        take_work();
        selection.render(&mut buffer);
        let work = take_work();
        assert!(work.rendered_rows <= usize::from(area.height), "{work:?}");
        assert!(
            work.style_scans <= usize::from(area.width) * usize::from(area.height) * 2,
            "a viewport repaint must not scan the offscreen source: {work:?}"
        );
    }
}

#[derive(Clone, Debug)]
struct Row {
    text: Range<usize>,
    indent: u16,
    gutter: u16,
}

/// Immutable display text. Row metadata refers to source bytes, not copied screen cells.
#[derive(Clone, Debug)]
pub(crate) struct Block {
    text: String,
    spans: Vec<(Range<usize>, Style)>,
    rows: Vec<Row>,
    gutters: Vec<Span<'static>>,
    source_body: Option<Range<usize>>,
    fields: Vec<(DisplayField, Range<usize>)>,
    markdown_body_rows: Option<usize>,
    unmarked: Option<Arc<Block>>,
}

impl Block {
    pub(crate) fn display_rows(&self) -> Vec<Line<'static>> {
        self.owned_rows(self.rows.len())
    }

    pub(crate) fn display_body_rows(&self) -> Vec<Line<'static>> {
        let body = self.unmarked.as_deref().unwrap_or(self);
        body.owned_rows(body.markdown_body_rows.unwrap_or(body.rows.len()))
    }

    fn owned_rows(&self, count: usize) -> Vec<Line<'static>> {
        (0..count)
            .map(|row| {
                let line = self.row_line(row);
                Line::from(
                    line.spans
                        .into_iter()
                        .map(|span| Span::styled(span.content.into_owned(), span.style))
                        .collect::<Vec<_>>(),
                )
                .style(line.style)
            })
            .collect()
    }

    pub(crate) fn prefixed(
        text: &str,
        prefix: &str,
        prefix_style: Style,
        style: Style,
        width: usize,
        trailing_blank: bool,
        preserve_empty: bool,
    ) -> Result<Self, crate::app::agent_markdown::ProjectionLimit> {
        let indent = prefix.width().min(usize::from(u16::MAX)) as u16;
        let (text, rows) = prose_rows(
            text,
            width.saturating_sub(usize::from(indent)),
            preserve_empty,
            !preserve_empty,
        );
        Self::prose(
            text,
            rows,
            prefix,
            (prefix_style, style),
            width,
            trailing_blank,
            preserve_empty,
        )
    }

    pub(crate) fn prose(
        text: &str,
        rows: Vec<ProseRow<'_>>,
        prefix: &str,
        (prefix_style, style): (Style, Style),
        width: usize,
        trailing_blank: bool,
        preserve_empty: bool,
    ) -> Result<Self, crate::app::agent_markdown::ProjectionLimit> {
        let indent = prefix.width().min(usize::from(u16::MAX)) as u16;
        #[cfg(test)]
        WORK.with(|work| {
            work.update(|mut stats| {
                stats.source_bytes += text.len();
                stats
            })
        });
        let mut block = Self {
            text: if text.is_empty() && !preserve_empty {
                String::new()
            } else {
                format!("{prefix}{text}")
            },
            spans: vec![
                (0..prefix.len(), prefix_style),
                (prefix.len()..prefix.len() + text.len(), style),
            ],
            rows: Vec::new(),
            gutters: Vec::new(),
            source_body: None,
            fields: Vec::new(),
            markdown_body_rows: None,
            unmarked: None,
        };
        if text.is_empty() && !preserve_empty {
            block.spans.clear();
            return Ok(if trailing_blank {
                block.with_blank()
            } else {
                block
            });
        }
        for row in rows {
            let range = row
                .source
                .ok_or(crate::app::agent_markdown::ProjectionLimit::SourceMapping)?;
            block.rows.push(Row {
                text: if row.first {
                    0
                } else {
                    prefix.len() + range.start
                }..prefix.len() + range.end,
                indent: if row.first || row.text.is_empty() {
                    0
                } else {
                    indent
                },
                gutter: 0,
            });
        }
        block.reproject_overflowing_rows(width)?;
        if trailing_blank {
            block.text.push('\n');
            block.rows.push(Row {
                text: block.text.len()..block.text.len(),
                indent: 0,
                gutter: 0,
            });
        }
        Ok(block)
    }

    fn reproject_overflowing_rows(
        &mut self,
        width: usize,
    ) -> Result<(), crate::app::agent_markdown::ProjectionLimit> {
        use crate::app::agent_markdown::ProjectionLimit;
        let Some(first) = self
            .rows
            .iter()
            .position(|row| self.text[row.text.clone()].width() + usize::from(row.indent) > width)
        else {
            return Ok(());
        };
        let mut rows = Vec::with_capacity(self.rows.len());
        rows.extend_from_slice(&self.rows[..first]);
        for (index, row) in self.rows.iter().enumerate().skip(first) {
            if self.text[row.text.clone()].width() + usize::from(row.indent) <= width {
                rows.push(row.clone());
                continue;
            }
            let projected = crate::app::agent_markdown::project_line(
                self.row_line(index),
                width.min(usize::from(u16::MAX)) as u16,
            )?;
            let prefix = " ".repeat(usize::from(row.indent));
            let mut consumed = row.text.start;
            for (index, line) in projected.into_iter().enumerate() {
                let text = line.to_string();
                let text = if index == 0 {
                    text.strip_prefix(&prefix)
                        .ok_or(ProjectionLimit::SourceMapping)?
                } else {
                    &text
                };
                rows.push(Row {
                    text: projected_source_range(&self.text, &mut consumed, row.text.end, text)?,
                    indent: if index == 0 { row.indent } else { 0 },
                    gutter: if index == 0 { row.gutter } else { 0 },
                });
            }
        }
        self.rows = rows;
        Ok(())
    }

    pub(crate) fn lines(
        lines: Vec<Line<'static>>,
        width: usize,
    ) -> Result<Self, crate::app::agent_markdown::ProjectionLimit> {
        let projected = lines
            .into_iter()
            .map(|line| {
                let rows = crate::app::agent_markdown::project_line(
                    line.clone(),
                    width.min(usize::from(u16::MAX)) as u16,
                )?;
                Ok((line, rows))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::projected(projected, false)
    }

    pub(crate) fn projected(
        lines: Vec<(Line<'static>, Vec<Line<'static>>)>,
        agent: bool,
    ) -> Result<Self, crate::app::agent_markdown::ProjectionLimit> {
        let mut block = Self {
            text: String::new(),
            spans: Vec::new(),
            rows: Vec::new(),
            gutters: Vec::new(),
            source_body: None,
            fields: Vec::new(),
            markdown_body_rows: None,
            unmarked: None,
        };
        let mut marked = false;
        for (index, (line, projected)) in lines.into_iter().enumerate() {
            if index > 0 {
                block.text.push('\n');
            }
            let nonempty = line
                .spans
                .iter()
                .any(|span| !span.content.trim().is_empty());
            let prefix = if agent && !marked && nonempty {
                marked = true;
                let offset = block.text.len();
                block.text.push_str("● ");
                block
                    .spans
                    .push((offset..block.text.len(), crate::theme::DOT_AGENT));
                Some(offset)
            } else {
                None
            };
            let start = block.text.len();
            for span in line.spans {
                let offset = block.text.len();
                block.text.push_str(&span.content);
                block
                    .spans
                    .push((offset..block.text.len(), line.style.patch(span.style)));
            }
            let end = block.text.len();
            let mut consumed = start;
            for (row_index, row) in projected.into_iter().enumerate() {
                let text: String = row.spans.iter().map(|span| span.content.as_ref()).collect();
                let range = projected_source_range(&block.text, &mut consumed, end, &text)?;
                block.rows.push(Row {
                    text: if row_index == 0 {
                        prefix.unwrap_or(range.start)
                    } else {
                        range.start
                    }..range.end,
                    indent: if agent && nonempty && !(prefix.is_some() && row_index == 0) {
                        2
                    } else {
                        0
                    },
                    gutter: 0,
                });
            }
        }
        Ok(block)
    }

    pub(crate) fn append_mapped(
        &mut self,
        source: &str,
        rows: Vec<(usize, Cow<'_, str>)>,
        gutter: &str,
        style: Style,
    ) -> Result<(), crate::app::agent_markdown::ProjectionLimit> {
        #[cfg(test)]
        WORK.with(|work| {
            work.update(|mut stats| {
                stats.source_bytes += source.len();
                stats
            })
        });
        if !self.rows.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.text.push_str(source);
        self.source_body = Some(start..self.text.len());
        self.spans.push((start..self.text.len(), style));
        let gutter_id = self.store_gutter(Span::styled(gutter.to_owned(), style))?;
        for (offset, piece) in rows {
            let end = offset + piece.len();
            if source.get(offset..end) != Some(piece.as_ref()) {
                return Err(crate::app::agent_markdown::ProjectionLimit::SourceMapping);
            }
            self.rows.push(Row {
                text: start + offset..start + end,
                indent: gutter.width().min(usize::from(u16::MAX)) as u16,
                gutter: gutter_id,
            });
        }
        Ok(())
    }

    fn store_gutter(
        &mut self,
        gutter: Span<'static>,
    ) -> Result<u16, crate::app::agent_markdown::ProjectionLimit> {
        let index = if let Some(index) = self.gutters.iter().position(|stored| *stored == gutter) {
            index
        } else {
            self.gutters.push(gutter);
            self.gutters.len() - 1
        };
        u16::try_from(index + 1)
            .map_err(|_| crate::app::agent_markdown::ProjectionLimit::CoordinateRange)
    }

    fn append_block(
        &mut self,
        mut block: Self,
    ) -> Result<(), crate::app::agent_markdown::ProjectionLimit> {
        if !self.rows.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.text.push_str(&block.text);
        self.spans.extend(
            block
                .spans
                .into_iter()
                .map(|(range, style)| (start + range.start..start + range.end, style)),
        );
        let gutter_offset = u16::try_from(self.gutters.len())
            .map_err(|_| crate::app::agent_markdown::ProjectionLimit::CoordinateRange)?;
        for row in &mut block.rows {
            row.text = start + row.text.start..start + row.text.end;
            if row.gutter > 0 {
                row.gutter = row
                    .gutter
                    .checked_add(gutter_offset)
                    .ok_or(crate::app::agent_markdown::ProjectionLimit::CoordinateRange)?;
            }
        }
        self.gutters.extend(block.gutters);
        self.rows.extend(block.rows);
        self.fields.extend(
            block
                .fields
                .into_iter()
                .map(|(field, range)| (field, start + range.start..start + range.end)),
        );
        Ok(())
    }

    pub(crate) fn mapped_lines(
        lines: Vec<Line<'static>>,
        mappings: Vec<(usize, LineSource)>,
        width: usize,
    ) -> Result<Self, crate::app::agent_markdown::ProjectionLimit> {
        use crate::app::agent_markdown::ProjectionLimit;
        let mut sources = vec![None; lines.len()];
        for (index, source) in mappings {
            *sources
                .get_mut(index)
                .ok_or(ProjectionLimit::SourceMapping)? = Some(source);
        }
        let mut lines = lines.into_iter().zip(sources).peekable();
        let mut block = Self::lines(Vec::new(), width)?;
        while let Some((line, mapping)) = lines.next() {
            let Some(mut mapping) = mapping else {
                block.append_block(Self::lines(vec![line], width)?)?;
                continue;
            };
            if mapping.source.is_none() {
                let text = line.to_string();
                let body = text
                    .get(mapping.gutter..)
                    .ok_or(ProjectionLimit::SourceMapping)?;
                mapping.source = Some(Arc::from(body));
                mapping.range = Some(0..body.len());
            }
            let source = mapping
                .source
                .clone()
                .ok_or(ProjectionLimit::SourceMapping)?;
            let first = mapping
                .range
                .clone()
                .ok_or(ProjectionLimit::SourceMapping)?;
            let mut end = first.end;
            let field = mapping.field;
            let mut group = vec![(line, mapping)];
            while let Some((_, Some(next))) = lines.peek() {
                let Some(next_source) = &next.source else {
                    break;
                };
                let Some(range) = &next.range else { break };
                if next.field != field
                    || !Arc::ptr_eq(&source, next_source)
                    || range.start < end
                    || !source
                        .get(end..range.start)
                        .is_some_and(|gap| gap.chars().all(char::is_whitespace))
                {
                    break;
                }
                end = range.end;
                if let Some((line, Some(mapping))) = lines.next() {
                    group.push((line, mapping));
                }
            }
            if !block.rows.is_empty() {
                block.text.push('\n');
            }
            let base = block.text.len();
            block.text.push_str(
                source
                    .get(first.start..end)
                    .ok_or(ProjectionLimit::SourceMapping)?,
            );
            if let Some(field) = field {
                if let Some((_, range)) = block.fields.last_mut().filter(|(previous, range)| {
                    *previous == field && range.end.saturating_add(1) == base
                }) {
                    range.end = block.text.len();
                } else {
                    block.fields.push((field, base..block.text.len()));
                }
            }
            for (line, mapping) in group {
                let range = mapping.range.ok_or(ProjectionLimit::SourceMapping)?;
                let text = line.to_string();
                let prefix = text
                    .get(..mapping.gutter)
                    .ok_or(ProjectionLimit::SourceMapping)?;
                let style = line.style.patch(
                    line.spans
                        .last()
                        .map_or(Style::default(), |span| span.style),
                );
                block.spans.push((
                    base + range.start - first.start..base + range.end - first.start,
                    style,
                ));
                let prefix_style = line.style.patch(
                    line.spans
                        .first()
                        .map_or(Style::default(), |span| span.style),
                );
                let gutter = block.store_gutter(Span::styled(prefix.to_owned(), prefix_style))?;
                let indent = prefix.width().min(usize::from(u16::MAX)) as u16;
                let mut consumed = base + range.start - first.start;
                let limit = base + range.end - first.start;
                for (index, row) in crate::app::agent_markdown::project_line(
                    line,
                    width.min(usize::from(u16::MAX)) as u16,
                )?
                .into_iter()
                .enumerate()
                {
                    let text = row.to_string();
                    let text = if index == 0 {
                        text.strip_prefix(prefix)
                            .ok_or(ProjectionLimit::SourceMapping)?
                    } else {
                        text.as_str()
                    };
                    block.rows.push(Row {
                        text: projected_source_range(&block.text, &mut consumed, limit, text)?,
                        indent: if index == 0 { indent } else { 0 },
                        gutter: if index == 0 { gutter } else { 0 },
                    });
                }
            }
        }
        Ok(block)
    }

    pub(crate) fn restyle_prefix(mut self, bytes: usize, style: Style) -> Self {
        if let Some((range, _)) = self.spans.first_mut() {
            if range.start == 0 && bytes < range.end {
                range.start = bytes;
                self.spans.insert(0, (0..bytes, style));
            }
        }
        self
    }

    pub(crate) fn append_marker(
        block: &mut Arc<Self>,
        marker: &str,
        width: usize,
    ) -> Result<(), crate::app::agent_markdown::ProjectionLimit> {
        let unmarked = block.markdown_body_rows.map(|_| block.clone());
        let display = Arc::make_mut(block);
        display.insert_marker(marker, width)?;
        display.unmarked = unmarked;
        Ok(())
    }

    fn insert_marker(
        &mut self,
        marker: &str,
        width: usize,
    ) -> Result<(), crate::app::agent_markdown::ProjectionLimit> {
        let Some(first) = self.rows.first() else {
            return Ok(());
        };
        let at = first.text.end;
        let marker = format!("  {marker}");
        let mut spans = Vec::with_capacity(self.spans.len() + 3);
        for (range, style) in &self.spans {
            if range.start < at {
                spans.push((range.start..range.end.min(at), *style));
            }
            if range.end > at {
                spans.push((
                    range.start.max(at) + marker.len()..range.end + marker.len(),
                    *style,
                ));
            }
        }
        spans.push((at..at + 2, Style::default()));
        spans.push((at + 2..at + marker.len(), crate::theme::DIM));
        spans.sort_by_key(|(range, _)| range.start);
        self.spans = spans;
        self.text.insert_str(at, &marker);
        for range in self
            .fields
            .iter_mut()
            .map(|(_, range)| range)
            .chain(self.source_body.iter_mut())
        {
            if range.start >= at {
                range.start += marker.len();
                range.end += marker.len();
            } else if range.end > at {
                range.end += marker.len();
            }
        }
        for (index, row) in self.rows.iter_mut().enumerate() {
            if index > 0 {
                row.text.start += marker.len();
            }
            row.text.end += marker.len();
        }
        let first = &self.rows[0];
        let mut consumed = first.text.start;
        let end = first.text.end;
        let rows = crate::app::agent_markdown::project_line(
            self.row_line(0),
            width.min(usize::from(u16::MAX)) as u16,
        )?;
        let mut projected = Vec::with_capacity(rows.len());
        for row in rows {
            let text: String = row.spans.iter().map(|span| span.content.as_ref()).collect();
            projected.push(Row {
                text: projected_source_range(&self.text, &mut consumed, end, &text)?,
                indent: 0,
                gutter: 0,
            });
        }
        self.rows.splice(..1, projected);
        Ok(())
    }

    pub(crate) fn finish_turn(block: &mut Arc<Self>) {
        if block.rows.last().is_none_or(|row| !row.text.is_empty()) {
            Arc::make_mut(block).push_blank();
        }
    }

    fn push_blank(&mut self) {
        self.text.push('\n');
        self.rows.push(Row {
            text: self.text.len()..self.text.len(),
            indent: 0,
            gutter: 0,
        });
    }

    pub(crate) fn with_blank(mut self) -> Self {
        self.push_blank();
        self
    }

    pub(crate) fn with_markdown_separator(mut self) -> Self {
        self.markdown_body_rows = Some(self.rows.len());
        self.push_blank();
        self
    }

    #[cfg(test)]
    pub(crate) fn lines_for_render(&self) -> Vec<Line<'static>> {
        (0..self.rows.len())
            .map(|row| {
                let line = self.row_line(row);
                Line::from(
                    line.spans
                        .into_iter()
                        .map(|span| Span::styled(span.content.into_owned(), span.style))
                        .collect::<Vec<_>>(),
                )
            })
            .collect()
    }

    fn row_line(&self, row: usize) -> Line<'_> {
        #[cfg(test)]
        WORK.with(|work| {
            work.update(|mut stats| {
                stats.rendered_rows += 1;
                stats
            })
        });
        let row = &self.rows[row];
        let mut spans = Vec::new();
        if row.indent > 0 {
            spans.push(
                row.gutter
                    .checked_sub(1)
                    .and_then(|index| self.gutters.get(usize::from(index)))
                    .cloned()
                    .unwrap_or_else(|| Span::raw(" ".repeat(usize::from(row.indent)))),
            );
        }
        let first = self
            .spans
            .partition_point(|(range, _)| range.end <= row.text.start);
        for (range, style) in self.spans[first..]
            .iter()
            .take_while(|(range, _)| range.start < row.text.end)
        {
            #[cfg(test)]
            WORK.with(|work| {
                work.update(|mut stats| {
                    stats.style_scans += 1;
                    stats
                })
            });
            let start = range.start.max(row.text.start);
            let end = range.end.min(row.text.end);
            if start < end {
                spans.push(Span::styled(&self.text[start..end], *style));
            }
        }
        Line::from(spans)
    }

    fn position(&self, row: usize, column: u16) -> Range<usize> {
        let row = &self.rows[row];
        let mut x = row.indent;
        let mut last = row.text.start..row.text.start;
        let text = Span::raw(&self.text[row.text.clone()]);
        for (byte, symbol) in display_graphemes(&text) {
            let offset = row.text.start + byte;
            let end = offset + symbol.len();
            let width = symbol.width().max(1).min(usize::from(u16::MAX)) as u16;
            last = offset..end;
            if column < x.saturating_add(width) {
                return last;
            }
            x = x.saturating_add(width);
        }
        last
    }
}

#[derive(Debug)]
pub(crate) struct Document {
    blocks: Vec<Arc<Block>>,
    ends: Vec<usize>,
    origins: Vec<ReadingSource>,
    keys: Vec<PresentationKey>,
    lookup: std::collections::HashMap<crate::transcript_entities::EntityId, usize>,
    source_revisions: Vec<crate::transcript_entities::Revision>,
}

#[derive(Clone, Debug)]
pub(crate) struct PresentationKey {
    pub(crate) members: Vec<crate::transcript_entities::Revision>,
    pub(crate) raw: bool,
    pub(crate) agent: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadingSource {
    pub(crate) turn: usize,
    pub(crate) message: Option<usize>,
    pub(crate) promoted_message: Option<usize>,
    pub(crate) active: bool,
    pub(crate) welcome: bool,
}

impl Document {
    #[cfg(test)]
    pub(crate) fn retained_layout(&self) -> RetainedLayout {
        let mut seen = std::collections::HashSet::new();
        let mut usage = RetainedLayout::default();
        for block in &self.blocks {
            if !seen.insert(Arc::as_ptr(block)) {
                continue;
            }
            usage.blocks += 1;
            usage.rows += block.rows.len();
            usage.row_capacity_bytes += block.rows.capacity() * std::mem::size_of::<Row>();
            usage.canonical_capacity_bytes += block.text.capacity();
            usage.span_capacity_bytes +=
                block.spans.capacity() * std::mem::size_of::<(Range<usize>, Style)>();
            usage.gutter_capacity_bytes +=
                block.gutters.capacity() * std::mem::size_of::<Span<'static>>();
            usage.gutter_capacity_bytes += block
                .gutters
                .iter()
                .map(|gutter| match &gutter.content {
                    Cow::Owned(text) => text.capacity(),
                    Cow::Borrowed(_) => 0,
                })
                .sum::<usize>();
        }
        usage
    }

    #[cfg(test)]
    pub(crate) fn new(blocks: Vec<Arc<Block>>) -> Self {
        Self::with_origins(blocks, Vec::new())
    }

    pub(crate) fn with_origins(blocks: Vec<Arc<Block>>, origins: Vec<ReadingSource>) -> Self {
        let mut total: usize = 0;
        let ends = blocks
            .iter()
            .map(|block| {
                total = total.saturating_add(block.rows.len());
                total
            })
            .collect();
        Self {
            blocks,
            ends,
            origins,
            keys: Vec::new(),
            lookup: std::collections::HashMap::new(),
            source_revisions: Vec::new(),
        }
    }

    pub(crate) fn with_source_revisions(
        mut self,
        revisions: impl Iterator<Item = crate::transcript_entities::Revision>,
    ) -> Self {
        self.source_revisions = revisions.collect();
        self
    }

    pub(crate) fn matches_source_revisions(
        &self,
        revisions: impl Iterator<Item = crate::transcript_entities::Revision>,
    ) -> bool {
        self.source_revisions.iter().copied().eq(revisions)
    }

    pub(crate) fn with_keys(mut self, keys: Vec<PresentationKey>) -> Self {
        self.lookup = keys
            .iter()
            .enumerate()
            .flat_map(|(index, key)| key.members.iter().map(move |revision| (revision.id, index)))
            .collect();
        self.keys = keys;
        self
    }

    pub(crate) fn reading_source(&self, row: usize) -> Option<(ReadingSource, usize)> {
        let (block, row) = self.row(row)?;
        let source = *self.origins.get(block)?;
        (!source.welcome).then_some((source, row))
    }

    pub(crate) fn height(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    fn row_for_byte(&self, block: usize, byte: usize) -> usize {
        let rows = &self.blocks[block].rows;
        let row = rows
            .partition_point(|row| row.text.end <= byte && row.text.start != byte)
            .min(rows.len().saturating_sub(1));
        if block == 0 {
            row
        } else {
            self.ends[block - 1] + row
        }
    }

    fn map_range(
        &self,
        block: usize,
        next: &Self,
        next_block: usize,
        range: Range<usize>,
    ) -> Option<Range<usize>> {
        let old = &self.blocks[block];
        let new = &next.blocks[next_block];
        if Arc::ptr_eq(old, new) {
            return Some(range);
        }
        let old_base = self.keys.get(block)?.members.first()?.source_base;
        let new_base = next.keys.get(next_block)?.members.first()?.source_base;
        if new_base > old_base {
            let removed = new_base - old_base;
            let body = old.source_body.as_ref()?;
            let next_body = new.source_body.as_ref()?;
            if range.start < body.start.checked_add(removed)? || range.end > body.end {
                return None;
            }
            let start = next_body
                .start
                .checked_add(range.start - body.start - removed)?;
            let mapped = start..start.checked_add(range.len())?;
            return (old.text.get(range) == new.text.get(mapped.clone())).then_some(mapped);
        }
        if let Some((field, old_range)) = old
            .fields
            .iter()
            .find(|(_, field)| range.start >= field.start && range.end <= field.end)
        {
            let mut matching = new.fields.iter().filter(|(next, _)| next == field);
            let (_, new_range) = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            let mapped = map_unchanged_range(
                old.text.get(old_range.clone())?,
                new.text.get(new_range.clone())?,
                range.start - old_range.start..range.end - old_range.start,
            )?;
            return Some(new_range.start + mapped.start..new_range.start + mapped.end);
        }
        map_unchanged_range(&old.text, &new.text, range)
    }

    fn row(&self, row: usize) -> Option<(usize, usize)> {
        let block = self.ends.partition_point(|end| *end <= row);
        (block < self.blocks.len()).then(|| {
            let before = if block == 0 { 0 } else { self.ends[block - 1] };
            (block, row - before)
        })
    }

    fn position(&self, row: usize, column: u16) -> Option<Position> {
        let (block, row) = self.row(row)?;
        Some(Position {
            block,
            text: self.blocks[block].position(row, column),
        })
    }

    fn row_padding(&self, row: usize, width: u16, alignment: Alignment) -> u16 {
        let Some((block, row)) = self.row(row) else {
            return 0;
        };
        let source = &self.blocks[block];
        let row = &source.rows[row];
        let text_width = source.text[row.text.clone()]
            .width()
            .saturating_add(row.indent.into());
        let padding = usize::from(width).saturating_sub(text_width) as u16;
        match alignment {
            Alignment::Right => padding,
            Alignment::Center => padding / 2,
            Alignment::Left => 0,
        }
    }

    fn boundary(&self, bottom: bool) -> Option<Position> {
        let rows: Box<dyn Iterator<Item = usize>> = if bottom {
            Box::new((0..self.height()).rev())
        } else {
            Box::new(0..self.height())
        };
        for row in rows {
            let position = self.position(row, if bottom { u16::MAX } else { 0 })?;
            if !position.text.is_empty() {
                return Some(position);
            }
        }
        None
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Position {
    block: usize,
    text: Range<usize>,
}

impl Position {
    fn key(&self) -> (usize, usize) {
        (self.block, self.text.start)
    }
}

pub(crate) struct ClickToken {
    key: PresentationKey,
    line: Range<usize>,
    text: String,
    word: (Range<usize>, Range<usize>),
    row: (Range<usize>, Range<usize>),
    previous: std::sync::Weak<Block>,
    area: Rect,
}

impl ClickToken {
    pub(crate) fn restore_revision(&mut self, revision: crate::transcript_entities::Revision) {
        if self.key.members.len() == 1 && self.key.members[0].id == revision.id {
            self.key.members[0] = revision;
        }
    }

    pub(crate) fn selection(
        &self,
        document: Arc<Document>,
        area: Rect,
        offset: usize,
        pointer: (u16, u16),
        count: u8,
    ) -> Option<Selection> {
        if !area.contains(pointer.into())
            || area.x != self.area.x
            || area.y != self.area.y
            || area.width != self.area.width
        {
            return None;
        }
        let block = *document.lookup.get(&self.key.members.first()?.id)?;
        let key = document.keys.get(block)?;
        if self.key.raw != key.raw
            || self.key.agent != key.agent
            || self
                .key
                .members
                .iter()
                .map(|member| member.id)
                .ne(key.members.iter().map(|member| member.id))
        {
            return None;
        }
        let current = &document.blocks[block];
        let range = if let Some(previous) = self.previous.upgrade() {
            if Arc::ptr_eq(&previous, current) {
                self.line.clone()
            } else {
                map_unchanged_range(&previous.text, &current.text, self.line.clone())?
            }
        } else {
            if !self.key.members.iter().zip(&key.members).all(|(old, new)| {
                old.source_base == new.source_base && new.replaced_at <= old.version
            }) {
                return None;
            }
            self.line.clone()
        };
        if current.text.get(range.clone()) != Some(self.text.as_str())
            || !grapheme_boundary(&current.text, range.start)
            || !grapheme_boundary(&current.text, range.end)
        {
            return None;
        }
        let endpoints = if count == 2 { &self.word } else { &self.row };
        let position = |bytes: &Range<usize>| Position {
            block,
            text: range.start + bytes.start - self.line.start
                ..range.start + bytes.end - self.line.start,
        };
        let mut selection = Selection::at(
            document.clone(),
            area,
            offset,
            pointer,
            position(&endpoints.0),
        );
        selection.focus = position(&endpoints.1);
        selection.moved = true;
        selection.atomic = true;
        Some(selection)
    }
}

#[derive(Clone)]
pub(crate) struct Selection {
    pub(crate) document: Arc<Document>,
    pub(crate) area: Rect,
    pub(crate) top: usize,
    anchor: Position,
    focus: Position,
    pointer: (u16, u16),
    dragging: bool,
    moved: bool,
    atomic: bool,
    released_at: Option<tokio::time::Instant>,
    alignment: Alignment,
    last_tick: tokio::time::Instant,
    remainder: f64,
    pending_tail: bool,
}

impl Selection {
    pub(crate) fn click_token(&self, word: ((u16, u16), (u16, u16))) -> Option<ClickToken> {
        let mut row = self.clone();
        row.select_cells(
            (self.area.x, self.pointer.1),
            (self.area.right().saturating_sub(1), self.pointer.1),
        );
        let block = row.anchor.block;
        if block != row.focus.block {
            return None;
        }
        let line = row.anchor.text.start.min(row.focus.text.start)
            ..row.anchor.text.end.max(row.focus.text.end);
        let mut word_selection = self.clone();
        word_selection.select_cells(word.0, word.1);
        if word_selection.anchor.block != block || word_selection.focus.block != block {
            return None;
        }
        let source = &self.document.blocks[block];
        Some(ClickToken {
            key: self.document.keys.get(block)?.clone(),
            text: source.text.get(line.clone())?.to_owned(),
            line,
            word: (word_selection.anchor.text, word_selection.focus.text),
            row: (row.anchor.text, row.focus.text),
            previous: Arc::downgrade(source),
            area: self.area,
        })
    }

    pub(crate) fn markdown_messages(
        &self,
    ) -> impl Iterator<Item = (crate::transcript_entities::Revision, Arc<Block>)> + '_ {
        let first = self.anchor.block.min(self.focus.block);
        let last = self.anchor.block.max(self.focus.block);
        self.document
            .keys
            .iter()
            .enumerate()
            .filter(move |(index, key)| *index >= first && *index <= last && key.agent && !key.raw)
            .filter_map(|(index, key)| {
                key.members.first().map(|revision| {
                    let block = &self.document.blocks[index];
                    (*revision, block.unmarked.as_ref().unwrap_or(block).clone())
                })
            })
    }

    pub(crate) fn raw_messages(
        &self,
    ) -> impl Iterator<Item = crate::transcript_entities::EntityId> + '_ {
        let first = self.anchor.block.min(self.focus.block);
        let last = self.anchor.block.max(self.focus.block);
        self.document
            .keys
            .iter()
            .enumerate()
            .filter(move |(index, key)| (*index >= first && *index <= last) && key.raw)
            .flat_map(|(_, key)| key.members.iter().map(|revision| revision.id))
    }

    pub(crate) fn reconcile(&mut self, document: Arc<Document>) -> bool {
        let old = &self.document;
        let at_tail = self.edge() < 0 && old.boundary(true).as_ref() == Some(&self.focus);
        let (start, end) = if self.anchor.key() <= self.focus.key() {
            (&self.anchor, &self.focus)
        } else {
            (&self.focus, &self.anchor)
        };
        let mut mapped = Vec::new();
        for index in start.block..=end.block {
            let Some(key) = old.keys.get(index) else {
                return false;
            };
            let Some(next) = key
                .members
                .first()
                .and_then(|revision| document.lookup.get(&revision.id))
                .copied()
            else {
                return false;
            };
            let Some(next_key) = document.keys.get(next) else {
                return false;
            };
            if key
                .members
                .iter()
                .map(|revision| revision.id)
                .ne(next_key.members.iter().map(|revision| revision.id))
                || mapped
                    .last()
                    .is_some_and(|(previous, _)| next != previous + 1)
            {
                return false;
            }
            let range = if index == start.block {
                start.text.start
            } else {
                0
            }..if index == end.block {
                end.text.end
            } else {
                old.blocks[index].text.len()
            };
            let Some(range) = old.map_range(index, &document, next, range) else {
                return false;
            };
            if !Arc::ptr_eq(&old.blocks[index], &document.blocks[next])
                && (!grapheme_boundary(&document.blocks[next].text, range.start)
                    || !grapheme_boundary(&document.blocks[next].text, range.end))
            {
                return false;
            }
            mapped.push((next, range));
        }
        let remap = |position: &Position| {
            let (block, range) = &mapped[position.block - start.block];
            Position {
                block: *block,
                text: if position == start && position == end {
                    range.clone()
                } else if position == start {
                    range.start..range.start + position.text.len()
                } else {
                    range.end - position.text.len()..range.end
                },
            }
        };
        let anchor = remap(&self.anchor);
        let focus = remap(&self.focus);
        let reading = old
            .row(self.top)
            .and_then(|(block, row)| {
                let revision = old.keys.get(block)?.members.first()?;
                let next = *document.lookup.get(&revision.id)?;
                let byte = old.blocks[block].rows[row].text.start;
                let mapped = old
                    .map_range(block, &document, next, byte..byte)
                    .map_or(byte.min(document.blocks[next].text.len()), |range| {
                        range.start
                    });
                Some(document.row_for_byte(next, mapped))
            })
            .or_else(|| {
                let (block, _) = old.row(self.top)?;
                (block..old.keys.len())
                    .chain((0..block).rev())
                    .find_map(|index| {
                        let revision = old.keys.get(index)?.members.first()?;
                        let next = *document.lookup.get(&revision.id)?;
                        Some(document.row_for_byte(next, 0))
                    })
            })
            .unwrap_or(0);
        self.anchor = anchor;
        self.focus = focus;
        self.top = reading;
        self.pending_tail |= at_tail && document.boundary(true).as_ref() != Some(&self.focus);
        self.document = document;
        true
    }

    pub(crate) fn new(
        document: Arc<Document>,
        area: Rect,
        offset: usize,
        column: u16,
        row: u16,
    ) -> Option<Self> {
        if !area.contains((column, row).into()) || area.is_empty() {
            return None;
        }
        let top = document
            .height()
            .saturating_sub(usize::from(area.height).saturating_add(offset));
        let alignment = crate::rtl::text_alignment();
        let absolute = top + usize::from(row - area.y);
        let anchor = document.position(
            absolute,
            column
                .saturating_sub(area.x)
                .saturating_sub(document.row_padding(absolute, area.width, alignment)),
        )?;
        if anchor.text.is_empty() && absolute + 1 == document.height() {
            return None;
        }
        Some(Self::at(document, area, offset, (column, row), anchor))
    }

    fn at(
        document: Arc<Document>,
        area: Rect,
        offset: usize,
        pointer: (u16, u16),
        anchor: Position,
    ) -> Self {
        let top = document
            .height()
            .saturating_sub(usize::from(area.height).saturating_add(offset));
        Self {
            document,
            area,
            top,
            focus: anchor.clone(),
            anchor,
            pointer,
            dragging: true,
            moved: false,
            atomic: false,
            released_at: None,
            alignment: crate::rtl::text_alignment(),
            last_tick: tokio::time::Instant::now(),
            remainder: 0.0,
            pending_tail: false,
        }
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub(crate) fn moved(&self) -> bool {
        self.moved
    }

    pub(crate) fn is_selection_or_gesture(&self) -> bool {
        self.dragging || self.moved
    }

    pub(crate) fn click_expired(&self) -> bool {
        self.released_at.is_some_and(|at| {
            tokio::time::Instant::now().duration_since(at) >= Duration::from_millis(500)
        })
    }

    pub(crate) fn stop(&mut self) {
        if self.dragging && !self.moved {
            self.released_at = Some(tokio::time::Instant::now());
        }
        self.dragging = false;
        self.remainder = 0.0;
        self.pending_tail = false;
    }

    pub(crate) fn select_cells(&mut self, start: (u16, u16), end: (u16, u16)) {
        self.pointer = start;
        self.update_focus_from_pointer();
        self.anchor = self.focus.clone();
        self.pointer = end;
        self.update_focus_from_pointer();
        self.moved = true;
        self.atomic = true;
    }

    fn edge(&self) -> i32 {
        if !self.dragging || !self.moved || self.atomic || self.area.height < 2 {
            return 0;
        }
        let band = 2.min(self.area.height / 2);
        let (_, row) = self.pointer;
        if row < self.area.y.saturating_add(band) {
            1
        } else if row >= self.area.bottom().saturating_sub(band) {
            -1
        } else {
            0
        }
    }

    pub(crate) fn would_scroll(&self) -> bool {
        match self.edge() {
            1 => self.top > 0,
            -1 => {
                self.pending_tail
                    || self.top
                        < self
                            .document
                            .height()
                            .saturating_sub(self.area.height.into())
            }
            _ => false,
        }
    }

    fn speed(&self) -> f64 {
        let distance = if self.edge() > 0 {
            self.pointer.1.saturating_sub(self.area.y)
        } else {
            self.area
                .bottom()
                .saturating_sub(1)
                .saturating_sub(self.pointer.1)
        };
        if distance == 0 {
            20.0
        } else {
            8.0
        }
    }

    pub(crate) fn needs_redraw(&self) -> bool {
        self.click_expired()
            || (self.would_scroll()
                && self.remainder
                    + tokio::time::Instant::now()
                        .duration_since(self.last_tick)
                        .min(Duration::from_millis(100))
                        .as_secs_f64()
                        * self.speed()
                    >= 1.0)
    }

    pub(crate) fn update(&mut self, column: u16, row: u16) {
        if self.atomic || !self.dragging || self.pointer == (column, row) {
            return;
        }
        let previous_edge = self.edge();
        self.pointer = (column, row);
        self.pending_tail = false;
        self.update_focus_from_pointer();
        self.moved = true;
        if self.edge() != previous_edge {
            self.last_tick = tokio::time::Instant::now();
            self.remainder = 0.0;
        }
    }

    pub(crate) fn scroll(&mut self, delta: isize) -> usize {
        let max = self
            .document
            .height()
            .saturating_sub(self.area.height.into());
        let previous = self.top;
        self.top = if delta >= 0 {
            self.top.saturating_sub(delta as usize)
        } else {
            self.top.saturating_add(delta.unsigned_abs())
        }
        .min(max);
        self.pending_tail = false;
        self.last_tick = tokio::time::Instant::now();
        self.remainder = 0.0;
        if self.top != previous && self.dragging && !self.atomic {
            self.update_focus_from_pointer();
            self.moved = true;
        }
        max.saturating_sub(self.top)
    }

    fn update_focus_from_pointer(&mut self) {
        let (column, row) = self.pointer;
        let local_row = row
            .saturating_sub(self.area.y)
            .min(self.area.height.saturating_sub(1));
        let absolute = self.top + usize::from(local_row);
        let bottom = self.document.height().saturating_sub(1);
        let position = if row >= self.area.bottom() && absolute >= bottom {
            self.document.boundary(true)
        } else {
            let padding =
                self.document
                    .row_padding(absolute.min(bottom), self.area.width, self.alignment);
            self.document.position(
                absolute.min(bottom),
                column
                    .saturating_sub(self.area.x)
                    .saturating_sub(padding)
                    .min(self.area.width.saturating_sub(1)),
            )
        };
        if let Some(position) = position {
            self.focus = if absolute >= bottom && position.text.is_empty() {
                self.document.boundary(true).unwrap_or(position)
            } else {
                position
            };
        }
    }

    pub(crate) fn tick(&mut self) -> bool {
        let now = tokio::time::Instant::now();
        let elapsed = now
            .duration_since(self.last_tick)
            .min(Duration::from_millis(100));
        self.last_tick = now;
        if !self.would_scroll() {
            self.remainder = 0.0;
            return false;
        }
        self.remainder += elapsed.as_secs_f64() * self.speed();
        let rows = self.remainder.floor() as usize;
        self.remainder -= rows as f64;
        if rows == 0 {
            return false;
        }
        let previous = self.top;
        let previous_focus = self.focus.clone();
        self.top = if self.edge() > 0 {
            self.top.saturating_sub(rows)
        } else {
            self.top.saturating_add(rows).min(
                self.document
                    .height()
                    .saturating_sub(self.area.height.into()),
            )
        };
        if self.pending_tail
            && self.edge() < 0
            && self.top.saturating_add(usize::from(self.area.height)) >= self.document.height()
        {
            if let Some(tail) = self.document.boundary(true) {
                self.focus = tail;
            }
            self.pending_tail = false;
        } else {
            self.update_focus_from_pointer();
        }
        self.top != previous || self.focus != previous_focus
    }

    pub(crate) fn selected_text(&self) -> Option<String> {
        if !self.moved {
            return None;
        }
        let (start, end) = if self.anchor.key() <= self.focus.key() {
            (&self.anchor, &self.focus)
        } else {
            (&self.focus, &self.anchor)
        };
        let mut text = String::new();
        for index in start.block..=end.block {
            if index > start.block {
                text.push('\n');
            }
            let block = &self.document.blocks[index];
            let from = if index == start.block {
                start.text.start
            } else {
                0
            };
            let to = if index == end.block {
                end.text.end
            } else {
                block.text.len()
            };
            text.push_str(&block.text[from..to]);
        }
        text.retain(|character| !character.is_control() || character.is_whitespace());
        Some(text.replace("\r\n", "\n").replace('\n', "\r\n"))
    }

    pub(crate) fn render(&self, buffer: &mut Buffer) {
        let (start, end) = if self.anchor.key() <= self.focus.key() {
            (&self.anchor, &self.focus)
        } else {
            (&self.focus, &self.anchor)
        };
        for y in 0..self.area.height {
            let Some((block, row)) = self.document.row(self.top + usize::from(y)) else {
                continue;
            };
            let source = &self.document.blocks[block];
            let padding = self.document.row_padding(
                self.top + usize::from(y),
                self.area.width,
                self.alignment,
            );
            #[cfg(test)]
            if self.document.keys.is_empty() {
                let line = source.row_line(row);
                buffer.set_line(
                    self.area.x + padding,
                    self.area.y + y,
                    &line,
                    self.area.width - padding,
                );
            }
            if !self.moved {
                continue;
            }

            let source_row = &source.rows[row];
            let mut x = padding.saturating_add(source_row.indent);
            let text = Span::raw(&source.text[source_row.text.clone()]);
            for (offset, symbol) in display_graphemes(&text) {
                let byte = source_row.text.start + offset;
                let end_byte = byte + symbol.len();
                let width = symbol.width().max(1).min(usize::from(u16::MAX)) as u16;
                let end_x = x.saturating_add(width);
                if (block, end_byte) > (start.block, start.text.start)
                    && (block, byte) < (end.block, end.text.end)
                {
                    for column in x..end_x.min(self.area.width) {
                        if let Some(cell) = buffer.cell_mut((self.area.x + column, self.area.y + y))
                        {
                            cell.modifier.insert(Modifier::REVERSED);
                        }
                    }
                }
                x = end_x;
            }
        }
    }
}

fn display_graphemes<'a>(span: &'a Span<'_>) -> impl Iterator<Item = (usize, &'a str)> + 'a {
    let source = span.content.as_ref();
    let mut consumed = 0;
    span.styled_graphemes(Style::default())
        .map(move |grapheme| {
            let start = consumed
                + source[consumed..]
                    .find(grapheme.symbol)
                    .expect("styled graphemes are ordered substrings of their source span");
            consumed = start + grapheme.symbol.len();
            (start, grapheme.symbol)
        })
}

fn projected_source_range(
    source: &str,
    consumed: &mut usize,
    limit: usize,
    rendered: &str,
) -> Result<Range<usize>, crate::app::agent_markdown::ProjectionLimit> {
    use crate::app::agent_markdown::ProjectionLimit;
    let span = Span::raw(rendered);
    let mut first = None;
    for grapheme in span.styled_graphemes(Style::default()) {
        let remaining = source
            .get(*consumed..limit)
            .ok_or(ProjectionLimit::SourceMapping)?;
        let skipped = remaining
            .find(grapheme.symbol)
            .ok_or(ProjectionLimit::SourceMapping)?;
        if !remaining[..skipped]
            .chars()
            .all(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(ProjectionLimit::SourceMapping);
        }
        let start = *consumed + skipped;
        first.get_or_insert(start);
        *consumed = start + grapheme.symbol.len();
    }
    Ok(first.unwrap_or(*consumed)..*consumed)
}

fn map_unchanged_range(old: &str, new: &str, range: Range<usize>) -> Option<Range<usize>> {
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    if range.end <= prefix {
        return Some(range);
    }
    let suffix = old.as_bytes()[prefix..]
        .iter()
        .rev()
        .zip(new.as_bytes()[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let old_end = old.len() - suffix;
    if range.start >= old_end {
        let start = new.len() - (old.len() - range.start);
        return Some(start..start + range.len());
    }
    None
}

fn grapheme_boundary(text: &str, byte: usize) -> bool {
    if byte == text.len() {
        return true;
    }
    let mut offset = 0usize;
    for grapheme in Span::raw(text).styled_graphemes(Style::default()) {
        let Some(skipped) = text[offset..].find(grapheme.symbol) else {
            return false;
        };
        let start = offset + skipped;
        if byte <= start {
            return text.is_char_boundary(byte);
        }
        offset = start + grapheme.symbol.len();
        if byte < offset {
            return false;
        }
        if byte == offset {
            return true;
        }
    }
    text.is_char_boundary(byte)
}
