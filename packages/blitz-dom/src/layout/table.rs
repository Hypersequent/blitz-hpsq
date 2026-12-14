use std::{ops::Range, sync::Arc};

use markup5ever::local_name;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use style::{Atom, computed_values::table_layout::T as TableLayout};
use taffy::{
    Dimension, LayoutPartialTree as _, ResolveOrZero, TrackSizingFunction, compute_leaf_layout,
    style_helpers,
};

use crate::BaseDocument;

use super::damage::{CONSTRUCT_BOX, CONSTRUCT_DESCENDENT, CONSTRUCT_FC};
use super::resolve_calc_value;

pub struct TableTreeWrapper<'doc> {
    pub(crate) doc: &'doc mut BaseDocument,
    pub(crate) ctx: Arc<TableContext>,
}

#[derive(Debug, Clone)]
pub struct TableContext {
    style: taffy::Style<Atom>,
    items: Vec<TableItem>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum TableItemKind {
    Row,
    Cell,
}

#[derive(Debug, Clone)]
pub struct TableItem {
    kind: TableItemKind,
    node_id: usize,
    style: taffy::Style<Atom>,
}

pub(crate) fn build_table_context(
    doc: &mut BaseDocument,
    table_root_node_id: usize,
) -> (TableContext, Vec<usize>) {
    let mut items: Vec<TableItem> = Vec::new();
    let mut row = 0u16;
    let mut col = 0u16;

    let root_node = &mut doc.nodes[table_root_node_id];

    let children = std::mem::take(&mut root_node.children);

    let Some(stylo_styles) = root_node.primary_styles() else {
        panic!("Ignoring table because it has no styles");
    };

    let mut style = super::damage::layout_style(&stylo_styles);
    style.grid_auto_columns = Vec::new();
    style.grid_auto_rows = Vec::new();

    let is_fixed = match stylo_styles.clone_table_layout() {
        TableLayout::Fixed => true,
        TableLayout::Auto => false,
    };

    // pdfmadness: `border-spacing` in the separated border model: a gap
    // between cells and the same distance around the outside.
    let mut column_gap = 0.0;
    if stylo_styles.clone_border_collapse() == style::computed_values::border_collapse::T::Separate
    {
        let spacing = stylo_styles.clone_border_spacing();
        let h = spacing.horizontal().to_f32_px();
        column_gap = h;
        let v = spacing.vertical().to_f32_px();
        style.gap = taffy::Size {
            width: style_helpers::length(h),
            height: style_helpers::length(v),
        };
        let grow = |padding: taffy::LengthPercentage, by: f32| {
            let raw = padding.into_raw();
            if raw.tag() == taffy::CompactLength::LENGTH_TAG {
                style_helpers::length(raw.value() + by)
            } else {
                padding
            }
        };
        style.padding = taffy::Rect {
            left: grow(style.padding.left, h),
            right: grow(style.padding.right, h),
            top: grow(style.padding.top, v),
            bottom: grow(style.padding.bottom, v),
        };
    }

    drop(stylo_styles);

    let mut column_sizes: Vec<taffy::Dimension> = Vec::new();
    for child_id in children.iter().copied() {
        collect_table_cells(
            doc,
            child_id,
            is_fixed,
            &mut row,
            &mut col,
            &mut items,
            &mut column_sizes,
            column_gap,
        );
    }

    // pdfmadness: with `table-layout: fixed`, a column without a width takes
    // an equal share of what is left and never grows with its content.
    // pdfmadness: keep percentage tracks at their declared share. Spread
    // the rest over length tracks only when there are no auto columns.
    let is_length =
        |dim: &Dimension| dim.tag() == taffy::CompactLength::LENGTH_TAG && dim.value() > 0.0;
    let spread_lengths = !style.size.width.is_auto()
        && column_sizes.iter().all(|dim| {
            is_length(dim) || (is_fixed && dim.tag() == taffy::CompactLength::PERCENT_TAG)
        });
    // pdfmadness: an auto table must not stretch to its containing block.
    // A definite minimum can still leave spare width after gaps and edges.
    if style.size.width.is_auto()
        && is_length(&style.min_size.width)
        && !column_sizes.is_empty()
        && column_sizes.iter().all(is_length)
    {
        let mut available =
            style.min_size.width.value() - column_gap * (column_sizes.len() - 1) as f32;
        if style.box_sizing == taffy::BoxSizing::BorderBox {
            let padding = style.padding.resolve_or_zero(None, resolve_calc_value);
            let border = style.border.resolve_or_zero(None, resolve_calc_value);
            available -= padding.left + padding.right + border.left + border.right;
        }
        let total: f32 = column_sizes.iter().map(|dim| dim.value()).sum();
        if available > total {
            for dim in &mut column_sizes {
                *dim = style_helpers::length(available * (dim.value() / total));
            }
        }
    }
    style.grid_template_columns = column_sizes
        .into_iter()
        .map(|dim| {
            if spread_lengths && is_length(&dim) {
                let track: TrackSizingFunction = style_helpers::minmax(
                    style_helpers::length(dim.value()),
                    style_helpers::fr(dim.value()),
                );
                track.into()
            } else if is_fixed && dim.is_auto() {
                let track: TrackSizingFunction = style_helpers::minmax(
                    style_helpers::length(0.0_f32),
                    style_helpers::fr(1.0_f32),
                );
                track.into()
            } else {
                TrackSizingFunction::from(dim).into()
            }
        })
        .collect();
    style.grid_template_rows = vec![style_helpers::auto(); row as usize];

    let layout_children = items
        .iter()
        .filter(|item| item.kind == TableItemKind::Cell)
        .map(|cell| cell.node_id)
        .collect();
    let root_node = &mut doc.nodes[table_root_node_id];
    root_node.children = children;

    (TableContext { style, items }, layout_children)
}

pub(crate) fn collect_table_cells(
    doc: &mut BaseDocument,
    node_id: usize,
    is_fixed: bool,
    row: &mut u16,
    col: &mut u16,
    cells: &mut Vec<TableItem>,
    columns: &mut Vec<Dimension>,
    column_gap: f32, // pdfmadness
) {
    let node = &doc.nodes[node_id];

    if !node.is_element() {
        return;
    }

    let Some(display) = node.primary_styles().map(|s| s.clone_display()) else {
        println!("Ignoring table descendent because it has no styles");
        return;
    };

    if display.outside() == DisplayOutside::None {
        node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
        return;
    }

    let first_item = cells.len(); // pdfmadness: first item of this row or group
    match display.inside() {
        DisplayInside::TableRowGroup
        | DisplayInside::TableHeaderGroup
        | DisplayInside::TableFooterGroup
        | DisplayInside::Contents => {
            let children = std::mem::take(&mut doc.nodes[node_id].children);
            for child_id in children.iter().copied() {
                doc.nodes[child_id]
                    .remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
                collect_table_cells(
                    doc, child_id, is_fixed, row, col, cells, columns, column_gap,
                );
            }
            doc.nodes[node_id].children = children;
        }
        DisplayInside::TableRow => {
            node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            *row += 1;
            *col = 0;

            {
                let stylo_style = &node.primary_styles().unwrap();
                let mut style = super::damage::layout_style(stylo_style);
                style.grid_column = taffy::Line {
                    start: style_helpers::line(0),
                    end: style_helpers::line(-1),
                };
                style.grid_row = taffy::Line {
                    start: style_helpers::line(*row as i16),
                    end: style_helpers::span(1),
                };
                cells.push(TableItem {
                    kind: TableItemKind::Row,
                    node_id,
                    style,
                });
            }

            let children = std::mem::take(&mut doc.nodes[node_id].children);
            for child_id in children.iter().copied() {
                collect_table_cells(
                    doc, child_id, is_fixed, row, col, cells, columns, column_gap,
                );
            }
            doc.nodes[node_id].children = children;
        }
        DisplayInside::TableCell => {
            // node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            let stylo_style = &node.primary_styles().unwrap();
            let colspan: u16 = node
                .attr(local_name!("colspan"))
                .and_then(|val| val.parse().ok())
                .unwrap_or(1)
                .clamp(1, 1000); // pdfmadness: HTML colspan limits
            let mut style = super::damage::layout_style(stylo_style);

            // TODO: account for padding/border/margin
            if *row == 1 {
                let column: Dimension = match style.size.width.tag() {
                    taffy::CompactLength::LENGTH_TAG => {
                        let len = style.size.width.value();
                        // pdfmadness: with `box-sizing: border-box` the width
                        // already includes the padding.
                        if style.box_sizing == taffy::BoxSizing::BorderBox {
                            style_helpers::length(len)
                        } else {
                            let padding = style.padding.resolve_or_zero(None, resolve_calc_value);
                            style_helpers::length(len + padding.left + padding.right)
                        }
                    }
                    taffy::CompactLength::PERCENT_TAG => {
                        style_helpers::percent(style.size.width.value())
                    }
                    taffy::CompactLength::AUTO_TAG => style_helpers::auto(),
                    _ => unreachable!(),
                };
                // pdfmadness: one track per spanned column. A declared length
                // already includes the internal gaps, which the grid adds back.
                let span = f32::from(colspan);
                let track = match column.tag() {
                    taffy::CompactLength::LENGTH_TAG => style_helpers::length(
                        ((column.value() - (span - 1.0) * column_gap) / span).max(0.0),
                    ),
                    taffy::CompactLength::PERCENT_TAG => {
                        style_helpers::percent(column.value() / span)
                    }
                    _ => column,
                };
                columns.extend(std::iter::repeat_n(track, colspan as usize));
            } else if !is_fixed
                && colspan == 1
                && (*col as usize) < columns.len()
                && taffy::CompactLength::LENGTH_TAG == style.size.width.tag()
            {
                let new_len = style.size.width.value();
                let tag = columns[*col as usize].tag();
                let value = columns[*col as usize].value();
                columns[*col as usize] = match tag {
                    taffy::CompactLength::LENGTH_TAG => style_helpers::length(value.max(new_len)),
                    taffy::CompactLength::AUTO_TAG => style_helpers::length(new_len),
                    taffy::CompactLength::PERCENT_TAG => style_helpers::percent(value),
                    _ => unreachable!(),
                }
            }

            style.grid_column = taffy::Line {
                start: style_helpers::line((*col + 1) as i16),
                end: style_helpers::span(colspan),
            };
            style.grid_row = taffy::Line {
                start: style_helpers::line(*row as i16),
                end: style_helpers::span(1),
            };
            style.size.width = style_helpers::auto();
            cells.push(TableItem {
                kind: TableItemKind::Cell,
                node_id,
                style,
            });

            *col += colspan;
            // pdfmadness: account for extra columns in any later row.
            if columns.len() < *col as usize {
                columns.resize(*col as usize, style_helpers::auto());
            }
        }
        DisplayInside::Flow
        | DisplayInside::FlowRoot
        | DisplayInside::Flex
        | DisplayInside::Grid => {
            node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            // Probably a table caption: ignore
            // println!(
            //     "Warning: ignoring non-table typed descendent of table ({:?})",
            //     display.inside()
            // );
        }
        DisplayInside::TableColumnGroup | DisplayInside::TableColumn | DisplayInside::Table => {
            node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            //Ignore
        }
        DisplayInside::None => {
            node.remove_damage(CONSTRUCT_DESCENDENT | CONSTRUCT_FC | CONSTRUCT_BOX);
            // Ignore
        }
    }

    // pdfmadness: reserve the bottom border painted through the cells
    // before computing vertical-align. A cell's own border wins, followed
    // by its row and finally its group. The final row is at the tail of
    // the group's items, so this needs no extra walk of the DOM.
    if matches!(
        display.inside(),
        DisplayInside::TableRow
            | DisplayInside::TableRowGroup
            | DisplayInside::TableHeaderGroup
            | DisplayInside::TableFooterGroup
    ) && let Some(styles) = doc.nodes[node_id].primary_styles()
        && styles.clone_border_collapse() == style::computed_values::border_collapse::T::Collapse
    {
        let width = styles.clone_border_bottom_width().to_f32_px();
        if width > 0.0 {
            for cell in cells[first_item..]
                .iter_mut()
                .rev()
                .take_while(|c| c.kind == TableItemKind::Cell)
            {
                if cell.style.border.bottom.into_raw().value() == 0.0 {
                    cell.style.border.bottom = style_helpers::length(width);
                }
            }
        }
    }
}

pub struct RangeIter(Range<usize>);

impl Iterator for RangeIter {
    type Item = taffy::NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(taffy::NodeId::from)
    }
}

impl taffy::TraversePartialTree for TableTreeWrapper<'_> {
    type ChildIter<'a>
        = RangeIter
    where
        Self: 'a;

    #[inline(always)]
    fn child_ids(&self, _node_id: taffy::NodeId) -> Self::ChildIter<'_> {
        RangeIter(0..self.ctx.items.len())
    }

    #[inline(always)]
    fn child_count(&self, node_id: taffy::NodeId) -> usize {
        self.doc.child_count(node_id)
    }

    #[inline(always)]
    fn get_child_id(&self, _node_id: taffy::NodeId, index: usize) -> taffy::NodeId {
        index.into()
    }
}
impl taffy::TraverseTree for TableTreeWrapper<'_> {}

impl taffy::LayoutPartialTree for TableTreeWrapper<'_> {
    type CoreContainerStyle<'a>
        = &'a taffy::Style<Atom>
    where
        Self: 'a;

    type CustomIdent = Atom;

    fn get_core_container_style(&self, _node_id: taffy::NodeId) -> &taffy::Style<Atom> {
        &self.ctx.style
    }

    fn resolve_calc_value(&self, calc_ptr: *const (), parent_size: f32) -> f32 {
        resolve_calc_value(calc_ptr, parent_size)
    }

    fn set_unrounded_layout(&mut self, node_id: taffy::NodeId, layout: &taffy::Layout) {
        let item = &self.ctx.items[usize::from(node_id)];
        let dom_id = item.node_id;
        let mut layout = *layout;
        // pdfmadness: `vertical-align: middle | bottom` on a cell that the
        // row made taller than its content.
        if item.kind == TableItemKind::Cell {
            let offset = self.cell_vertical_offset(dom_id, &layout);
            if offset > 0.25 {
                if self.doc.nodes[dom_id].flags.is_inline_root() {
                    // Text and inline boxes laid out directly in the cell
                    // are placed from the cell's content box: move that.
                    layout.padding.top += offset;
                    layout.padding.bottom = (layout.padding.bottom - offset).max(0.0);
                } else {
                    let children: Vec<usize> = self.doc.nodes[dom_id]
                        .layout_children
                        .borrow()
                        .as_deref()
                        .map(|c| c.to_vec())
                        .unwrap_or_default();
                    for child in children {
                        self.doc.nodes[child].unrounded_layout.location.y += offset;
                    }
                }
            }
        }
        self.doc
            .set_unrounded_layout(taffy::NodeId::from(dom_id), &layout)
    }

    fn compute_child_layout(
        &mut self,
        node_id: taffy::NodeId,
        inputs: taffy::tree::LayoutInput,
    ) -> taffy::LayoutOutput {
        let cell = &self.ctx.items[usize::from(node_id)];
        match cell.kind {
            TableItemKind::Row => {
                compute_leaf_layout(inputs, &cell.style, resolve_calc_value, |_, _| {
                    taffy::Size::ZERO
                })
            }
            TableItemKind::Cell => {
                // pdfmadness: the grid and the cell must measure the same border.
                self.doc.nodes[cell.node_id].style.border.bottom = cell.style.border.bottom;
                let node_id = taffy::NodeId::from(cell.node_id);
                self.doc.compute_child_layout(node_id, inputs)
            }
        }
    }
}

impl TableTreeWrapper<'_> {
    /// pdfmadness: how far the content of a cell moves down for its
    /// `vertical-align`, given the box the row gave it.
    fn cell_vertical_offset(&mut self, dom_id: usize, layout: &taffy::Layout) -> f32 {
        use style::values::generics::box_::{VerticalAlign, VerticalAlignKeyword};
        let factor = match self.doc.nodes[dom_id]
            .primary_styles()
            .map(|s| s.clone_vertical_align())
        {
            Some(VerticalAlign::Keyword(VerticalAlignKeyword::Middle)) => 0.5,
            Some(VerticalAlign::Keyword(VerticalAlignKeyword::Bottom)) => 1.0,
            _ => return 0.0,
        };
        let natural = self.doc.compute_child_layout(
            taffy::NodeId::from(dom_id),
            taffy::tree::LayoutInput {
                run_mode: taffy::RunMode::ComputeSize,
                sizing_mode: taffy::SizingMode::ContentSize,
                axis: taffy::RequestedAxis::Vertical,
                known_dimensions: taffy::Size {
                    width: Some(layout.size.width),
                    height: None,
                },
                parent_size: taffy::Size {
                    width: Some(layout.size.width),
                    height: None,
                },
                available_space: taffy::Size {
                    width: taffy::AvailableSpace::Definite(layout.size.width),
                    height: taffy::AvailableSpace::MaxContent,
                },
                vertical_margins_are_collapsible: taffy::Line::FALSE,
            },
        );
        ((layout.size.height - natural.size.height) * factor).max(0.0)
    }
}

impl taffy::LayoutGridContainer for TableTreeWrapper<'_> {
    type GridContainerStyle<'a>
        = &'a taffy::Style<Atom>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = &'a taffy::Style<Atom>
    where
        Self: 'a;

    fn get_grid_container_style(&self, node_id: taffy::NodeId) -> Self::GridContainerStyle<'_> {
        self.get_core_container_style(node_id)
    }

    fn get_grid_child_style(&self, child_node_id: taffy::NodeId) -> Self::GridItemStyle<'_> {
        &self.ctx.items[usize::from(child_node_id)].style
    }
}
