use parley::AlignmentOptions;
use taffy::{
    AvailableSpace, LayoutPartialTree as _, MaybeMath as _, MaybeResolve as _, NodeId, Position,
    ResolveOrZero as _, Size, compute_leaf_layout,
};

use super::resolve_calc_value;
use crate::BaseDocument;
// pdfmadness: CSS alignment is resolved after Parley chooses line breaks.
use crate::node::{Strut, TextLayout};
use std::collections::HashMap;

impl BaseDocument {
    pub(crate) fn compute_inline_layout(
        &mut self,
        node_id: usize,
        inputs: taffy::tree::LayoutInput,
    ) -> taffy::LayoutOutput {
        let scale = self.viewport.scale();

        // Take inline layout to satisfy borrow checker
        let mut inline_layout = self.nodes[node_id]
            .data
            .downcast_element_mut()
            .unwrap()
            .take_inline_layout()
            .unwrap();

        // TODO: eliminate clone
        let style = self.nodes[node_id].style.clone();

        let output = compute_leaf_layout(
            inputs,
            &style,
            resolve_calc_value,
            |_known_dimensions, available_space| {
                // Short circuit if inline context contains no text or inline boxes
                if inline_layout.text.is_empty() && inline_layout.layout.inline_boxes().is_empty() {
                    return Size::ZERO;
                }

                // pdfmadness: measure on a clone before changing box sizes or
                // insets. A late intrinsic query must not clobber final layout.
                let mut measured;
                let inline_layout = if inputs.run_mode == taffy::RunMode::ComputeSize {
                    measured = inline_layout.clone();
                    &mut *measured
                } else {
                    &mut *inline_layout
                };

                // Compute size of inline boxes
                let child_inputs = taffy::tree::LayoutInput {
                    known_dimensions: Size::NONE,
                    available_space,
                    parent_size: available_space.into_options(),
                    ..inputs
                };
                // pdfmadness: Parley always counts a box as ascent. Give it the
                // real width but zero height, so we get unpolluted text metrics.
                let mut boxes = HashMap::new();
                for ibox in inline_layout.layout.inline_boxes_mut() {
                    let id = ibox.id as usize;
                    let style = &self.nodes[id].style;
                    let margin = style
                        .margin
                        .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);

                    if style.position == Position::Absolute {
                        ibox.width = 0.0;
                        ibox.height = 0.0;
                    } else {
                        // A baseline can depend on the last line of a nested block.
                        // Obtain its actual layout even on the measurement pass.
                        let output = self.compute_child_layout(
                            NodeId::from(ibox.id),
                            taffy::tree::LayoutInput {
                                run_mode: taffy::RunMode::PerformLayout,
                                ..child_inputs
                            },
                        );
                        ibox.width = (margin.left + margin.right + output.size.width) * scale;
                        ibox.height = 0.0;
                        let height = (margin.top + margin.bottom + output.size.height) * scale;
                        let alignment = self.box_alignment(
                            id,
                            height,
                            margin.top,
                            child_inputs.parent_size,
                            inline_layout.strut,
                        );
                        boxes.insert(
                            ibox.id,
                            InlinePosition {
                                height,
                                alignment,
                                y: 0.0,
                            },
                        );
                    }
                }

                // pdfmadness: `white-space: nowrap` (text-wrap-mode: nowrap) on the
                // block: lines are never broken, and its min-content width is
                // its max-content width.
                let nowrap = self.nodes[node_id]
                    .primary_styles()
                    .map(|s| {
                        s.get_inherited_text().text_wrap_mode
                            == style::computed_values::text_wrap_mode::T::Nowrap
                    })
                    .unwrap_or(false);

                // Determine width
                let padding = style
                    .padding
                    .resolve_or_zero(inputs.parent_size, resolve_calc_value);
                let border = style
                    .border
                    .resolve_or_zero(inputs.parent_size, resolve_calc_value);
                let container_pb = padding + border;
                inline_layout.content_top = container_pb.top;
                let pbw = container_pb.horizontal_components().sum() * scale;

                let width = inputs
                    .known_dimensions
                    .width
                    .map(|w| (w * scale) - pbw)
                    .unwrap_or_else(|| {
                        // TODO: Cache content widths.
                        //
                        // This is a little tricky as the size of the inline boxes may depend on whether we are sizing under
                        // and a min-content or max-content constraint. So if we want to compute both widths in one pass then
                        // we need to store both a min-content and max-content size on each box.
                        let content_sizes = inline_layout.layout.calculate_content_widths();
                        let computed_width = match available_space.width {
                            _ if nowrap => content_sizes.max,
                            AvailableSpace::MinContent => content_sizes.min,
                            AvailableSpace::MaxContent => content_sizes.max,
                            AvailableSpace::Definite(limit) => (limit * scale)
                                .min(content_sizes.max)
                                .max(content_sizes.min),
                        }
                        .ceil();
                        let style_width = style
                            .size
                            .width
                            .maybe_resolve(inputs.parent_size.width, resolve_calc_value)
                            .map(|w| w * scale);
                        let min_width = style
                            .min_size
                            .width
                            .maybe_resolve(inputs.parent_size.width, resolve_calc_value)
                            .map(|w| w * scale);
                        let max_width = style
                            .max_size
                            .width
                            .maybe_resolve(inputs.parent_size.width, resolve_calc_value)
                            .map(|w| w * scale);

                        (style_width)
                            .unwrap_or(computed_width + pbw)
                            .max(computed_width)
                            .maybe_clamp(min_width, max_width)
                            - pbw
                    });

                inline_layout
                    .layout
                    .break_all_lines(if nowrap { None } else { Some(width) });
                if inputs.run_mode == taffy::RunMode::ComputeSize {
                    return taffy::Size {
                        width: width.ceil() / scale,
                        height: align_lines(inline_layout, &mut boxes) / scale,
                    };
                }

                let alignment = self.nodes[node_id]
                    .primary_styles()
                    .map(|s| {
                        use parley::layout::Alignment;
                        use style::values::specified::TextAlignKeyword;

                        // pdfmadness: `start` and `end` follow the CSS direction
                        // of the block, not the direction of its first strong
                        // character (which is what parley's Start/End use).
                        let rtl = s.get_inherited_box().direction
                            == style::computed_values::direction::T::Rtl;
                        match s.clone_text_align() {
                            TextAlignKeyword::Start if rtl => Alignment::Right,
                            TextAlignKeyword::Start => Alignment::Left,
                            TextAlignKeyword::End if rtl => Alignment::Left,
                            TextAlignKeyword::End => Alignment::Right,
                            TextAlignKeyword::Left => Alignment::Left,
                            TextAlignKeyword::Right => Alignment::Right,
                            TextAlignKeyword::Center => Alignment::Center,
                            TextAlignKeyword::Justify => Alignment::Justify,
                            TextAlignKeyword::MozCenter => Alignment::Center,
                            TextAlignKeyword::MozLeft => Alignment::Left,
                            TextAlignKeyword::MozRight => Alignment::Right,
                        }
                    })
                    .unwrap_or(parley::layout::Alignment::Left);

                inline_layout.layout.align(
                    Some(width),
                    alignment,
                    AlignmentOptions {
                        align_when_overflowing: false,
                    },
                );

                // pdfmadness: resolve line geometry before storing box positions.
                let height = align_lines(inline_layout, &mut boxes);
                // Store sizes and positions of inline boxes
                for line in TextLayout::content_lines(&inline_layout.layout) {
                    for item in line.items() {
                        if let parley::layout::PositionedLayoutItem::InlineBox(ibox) = item {
                            let node = &mut self.nodes[ibox.id as usize];
                            let padding = node
                                .style
                                .padding
                                .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                            let border = node
                                .style
                                .border
                                .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);
                            let margin = node
                                .style
                                .margin
                                .resolve_or_zero(child_inputs.parent_size, resolve_calc_value);

                            // Resolve inset
                            let left = node
                                .style
                                .inset
                                .left
                                .maybe_resolve(child_inputs.parent_size.width, resolve_calc_value);
                            let right = node
                                .style
                                .inset
                                .right
                                .maybe_resolve(child_inputs.parent_size.width, resolve_calc_value);
                            let top = node
                                .style
                                .inset
                                .top
                                .maybe_resolve(child_inputs.parent_size.height, resolve_calc_value);
                            let bottom = node
                                .style
                                .inset
                                .bottom
                                .maybe_resolve(child_inputs.parent_size.height, resolve_calc_value);

                            if node.style.position == Position::Absolute {
                                let output =
                                    self.compute_child_layout(NodeId::from(ibox.id), child_inputs);

                                let layout = &mut self.nodes[ibox.id as usize].unrounded_layout;
                                layout.size = output.size;

                                // TODO: Implement absolute positioning
                                layout.location.x = left
                                    .or_else(|| {
                                        child_inputs
                                            .parent_size
                                            .width
                                            .zip(right)
                                            .map(|(w, r)| w - r)
                                    })
                                    .unwrap_or((ibox.x / scale) + margin.left + container_pb.left);
                                layout.location.y = top
                                    .or_else(|| {
                                        child_inputs
                                            .parent_size
                                            .height
                                            .zip(bottom)
                                            .map(|(w, r)| w - r)
                                    })
                                    .unwrap_or((ibox.y / scale) + margin.top + container_pb.top);

                                layout.padding = padding; //.map(|p| p / scale);
                                layout.border = border; //.map(|p| p / scale);
                            } else {
                                let layout = &mut node.unrounded_layout;
                                layout.size.width =
                                    (ibox.width / scale) - margin.left - margin.right;
                                layout.size.height =
                                    (ibox.height / scale) - margin.top - margin.bottom;
                                layout.location.x =
                                    (ibox.x / scale) + margin.left + container_pb.left;
                                layout.location.y =
                                    (boxes[&ibox.id].y / scale) + margin.top + container_pb.top;
                                layout.padding = padding; //.map(|p| p / scale);
                                layout.border = border; //.map(|p| p / scale);
                            }
                        }
                    }
                }

                // println!("INLINE LAYOUT FOR {:?}. max_advance: {:?}", node_id, max_advance);
                // dbg!(&inline_layout.text);
                // println!("Computed: w: {} h: {}", inline_layout.layout.width(), inline_layout.layout.height());
                // println!("known_dimensions: w: {:?} h: {:?}", inputs.known_dimensions.width, inputs.known_dimensions.height);
                // println!("\n");

                inputs.known_dimensions.unwrap_or(taffy::Size {
                    width: inline_layout.layout.width().ceil() / scale,
                    height: height / scale,
                })
            },
        );

        // Put layout back
        self.nodes[node_id]
            .data
            .downcast_element_mut()
            .unwrap()
            .inline_layout_data = Some(inline_layout);

        output
    }
}

// pdfmadness: top/bottom align to the finished line. All other values
// determine the distance from the margin edge to the parent's baseline.
#[derive(Clone, Copy)]
enum Alignment {
    Top,
    Bottom,
    Baseline(f32),
}

struct InlinePosition {
    height: f32,
    alignment: Alignment,
    y: f32,
}

impl BaseDocument {
    fn box_alignment(
        &self,
        id: usize,
        height: f32,
        margin_top: f32,
        parent: Size<Option<f32>>,
        strut: Strut,
    ) -> Alignment {
        use style::values::{
            computed::Overflow,
            generics::box_::{VerticalAlign, VerticalAlignKeyword as K},
        };
        let node = &self.nodes[id];
        let Some(style) = node.primary_styles() else {
            return Alignment::Baseline(height);
        };
        let scale = self.viewport.scale();
        let shift = match style.clone_vertical_align() {
            VerticalAlign::Keyword(K::Top) => return Alignment::Top,
            VerticalAlign::Keyword(K::Bottom) => return Alignment::Bottom,
            VerticalAlign::Keyword(K::Middle) => {
                return Alignment::Baseline((height + strut.x_height) / 2.0);
            }
            VerticalAlign::Keyword(K::TextTop) => return Alignment::Baseline(strut.ascent),
            VerticalAlign::Keyword(K::TextBottom) => {
                return Alignment::Baseline(height - strut.descent);
            }
            VerticalAlign::Keyword(K::Baseline) => 0.0,
            VerticalAlign::Keyword(K::Sub) => -(strut.font_size / 5.0 + scale).round(),
            VerticalAlign::Keyword(K::Super) => (strut.font_size / 3.0 + scale).round(),
            VerticalAlign::Length(value) => {
                let text = crate::stylo_to_parley::style(id, &style);
                let line_height =
                    super::construct::resolve_line_height(text.line_height, text.font_size);
                value
                    .resolve(style::values::computed::Length::new(line_height))
                    .px()
                    * scale
            }
        };
        // Inline-blocks expose the last line unless overflow clips it.
        // Inline flex containers use the first item's first baseline.
        let flex = node.style.display == taffy::Display::Flex;
        if flex
            || (style.clone_overflow_x() == Overflow::Visible
                && style.clone_overflow_y() == Overflow::Visible)
        {
            let padding = node
                .style
                .padding
                .resolve_or_zero(parent, resolve_calc_value);
            let border = node
                .style
                .border
                .resolve_or_zero(parent, resolve_calc_value);
            if let Some(y) = self.content_baseline(id, flex, padding.top + border.top, 0) {
                return Alignment::Baseline((margin_top + y) * scale + shift);
            }
        }
        Alignment::Baseline(height + shift)
    }

    fn content_baseline(&self, id: usize, first: bool, inset: f32, depth: usize) -> Option<f32> {
        if depth >= 128 {
            return None;
        }
        let node = &self.nodes[id];
        if let Some(text) = node.element_data()?.inline_layout_data.as_deref() {
            let line = if first {
                text.lines().next()
            } else {
                text.lines().last()
            }?;
            return Some(inset + line.1.baseline / self.viewport.scale());
        }
        let children = node.layout_children.borrow();
        let child_baseline = |child: &usize| {
            let child = &self.nodes[*child];
            if child.style.position == Position::Absolute
                || child.style.display == taffy::Display::None
            {
                return None;
            }
            let layout = &child.unrounded_layout;
            let baseline = self.content_baseline(
                child.id,
                first,
                layout.border.top + layout.padding.top,
                depth + 1,
            );
            // Synthesize a baseline for a flex item with no line of its own.
            let y = baseline.or_else(|| {
                (first && node.style.display == taffy::Display::Flex)
                    .then_some(layout.size.height - layout.border.bottom - layout.padding.bottom)
            })?;
            Some(layout.location.y + y)
        };
        let mut children = children.as_ref()?.iter();
        if first {
            children.find_map(child_baseline)
        } else {
            children.rev().find_map(child_baseline)
        }
    }
}

/// pdfmadness: CSS 2.1 §10.8.1. First fit the strut, text and baseline-relative
/// boxes. Top/bottom can only increase the opposite side of that interval.
/// Resolve their positions once its final extent is known.
fn align_lines(text: &mut TextLayout, boxes: &mut HashMap<u64, InlinePosition>) -> f32 {
    text.aligned.clear();
    if boxes.is_empty() {
        return TextLayout::content_lines(&text.layout)
            .map(|l| f64::from(l.metrics().line_height))
            .sum::<f64>() as f32;
    }
    for item in text.layout.inline_boxes_mut() {
        if let Some(b) = boxes.get(&item.id) {
            item.height = b.height;
        }
    }
    let strut = text.strut;
    let mut y = 0.0;
    let mut original_y: f64 = 0.0;
    for line in TextLayout::content_lines(&text.layout) {
        let mut m = *line.metrics();
        let text_above = m.baseline - original_y.round() as f32;
        original_y += f64::from(m.line_height);
        let mut above = text_above;
        let mut below = m.line_height - above;
        let (mut top, mut bottom) = (0.0_f32, 0.0_f32);
        let ids = line.items().filter_map(|item| match item {
            parley::layout::PositionedLayoutItem::InlineBox(b) => Some(b.id),
            _ => None,
        });
        for b in ids.clone().filter_map(|id| boxes.get(&id)) {
            above = above.max(strut.baseline);
            below = below.max(strut.height - strut.baseline);
            match b.alignment {
                Alignment::Top => top = top.max(b.height),
                Alignment::Bottom => bottom = bottom.max(b.height),
                Alignment::Baseline(offset) => {
                    above = above.max(offset);
                    below = below.max(b.height - offset);
                }
            }
        }
        below = below.max(top - above);
        above = above.max(bottom - below);
        m.min_coord = y;
        m.baseline = y + above;
        m.line_height = above + below;
        y += m.line_height;
        m.max_coord = y;
        for id in ids {
            if let Some(b) = boxes.get_mut(&id) {
                b.y = match b.alignment {
                    Alignment::Top => m.min_coord,
                    Alignment::Bottom => m.max_coord - b.height,
                    Alignment::Baseline(offset) => m.baseline - offset,
                };
            }
        }
        text.aligned.push(m);
    }
    y
}
