//! Preliminary display-list generation for document painting.
//!
//! This does not yet implement the complete CSS painting model and must not
//! be used as a faithful page screenshot.

use std::collections::HashMap;

use crate::css_cascade::ComputedStyle;
use crate::css_values::property::{CssValue, PropertyId};
use crate::css_values::types::display::{Display, Visibility};
use crate::dom::node::{NodeData, NodeId};
use crate::dom::Dom;
use crate::layout::{DOMRect, LayoutEngine};

/// A basic operation in document order, prior to rasterization.
#[derive(Debug, Clone)]
pub enum PaintCommand {
    Background {
        rect: DOMRect,
        rgba: (u8, u8, u8, f32),
    },
    Text {
        rect: DOMRect,
        text: String,
        rgba: (u8, u8, u8, f32),
    },
}

/// Build a preliminary display list using already resolved layout styles.
pub fn build_display_list(
    dom: &Dom,
    styles: &HashMap<NodeId, ComputedStyle>,
    layout: &mut LayoutEngine,
) -> Vec<PaintCommand> {
    layout.compute_with_styles(dom, styles);
    let mut commands = Vec::new();
    let mut stack = vec![(NodeId::DOCUMENT, None)];
    while let Some((id, parent_style)) = stack.pop() {
        let Some(node) = dom.get(id) else { continue };
        let mut inherited = parent_style;
        match &node.data {
            NodeData::Element(element) => {
                if matches!(
                    element.name.local.to_ascii_lowercase().as_str(),
                    "head" | "script" | "style" | "template"
                ) {
                    continue;
                }
                if let Some(style) = styles.get(&id) {
                    if matches!(
                        style.get(&PropertyId::Display),
                        Some(CssValue::Display(Display::None))
                    ) {
                        continue;
                    }
                    inherited = Some(id);
                    let visible = !matches!(
                        style.get(&PropertyId::Visibility),
                        Some(CssValue::Visibility(
                            Visibility::Hidden | Visibility::Collapse
                        ))
                    );
                    if visible {
                        if let Some(CssValue::Color(color)) =
                            style.get(&PropertyId::BackgroundColor)
                        {
                            let rgba = color.to_rgba();
                            if rgba.3 > 0.0 {
                                commands.push(PaintCommand::Background {
                                    rect: layout.get_bounding_rect(dom, id),
                                    rgba,
                                });
                            }
                        }
                    }
                }
            }
            NodeData::Text(text) if !text.trim().is_empty() => {
                let style = parent_style.and_then(|parent| styles.get(&parent));
                if !matches!(
                    style.and_then(|s| s.get(&PropertyId::Visibility)),
                    Some(CssValue::Visibility(
                        Visibility::Hidden | Visibility::Collapse
                    ))
                ) {
                    let rgba = match style.and_then(|s| s.get(&PropertyId::Color)) {
                        Some(CssValue::Color(color)) => color.to_rgba(),
                        _ => (0, 0, 0, 1.0),
                    };
                    commands.push(PaintCommand::Text {
                        rect: layout.get_bounding_rect(dom, id),
                        text: text.clone(),
                        rgba,
                    });
                }
            }
            _ => {}
        }
        for child in dom.children(id).into_iter().rev() {
            stack.push((child, inherited));
        }
    }
    commands
}

/// Whether a paint rect can put pixels inside the viewport.
fn intersects_viewport(rect: &DOMRect, width: u32, height: u32) -> bool {
    let w = width as f64;
    let h = height as f64;
    rect.x + rect.width > 0.0 && rect.y + rect.height > 0.0 && rect.x < w && rect.y < h
}

/// Rasterize a preliminary display list. This is not yet a faithful screenshot.
pub fn rasterize_preview(commands: &[PaintCommand], width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let mut canvas = crate::canvas::Canvas2D::new(width, height, "linux".into(), 0)?;
    canvas.set_fill_color(255, 255, 255, 1.0);
    canvas.fill_rect(0.0, 0.0, width as f32, height as f32);
    canvas.set_font("16px sans-serif");
    // Text leaves the layout engine with approximate boxes; when several end
    // up on the same spot (unsupported flow inside deeply nested SPDI pages)
    // the render stacks them into an unreadable blob. Nudge a run down until
    // it no longer overlaps what is already drawn, which keeps normal pages
    // untouched and makes the proof screenshot readable.
    let mut occupied: Vec<(f32, f32, f32, f32)> = Vec::new();
    for command in commands {
        match command {
            PaintCommand::Background { rect, rgba } => {
                if !intersects_viewport(rect, width, height) {
                    continue;
                }
                canvas.set_fill_color(rgba.0, rgba.1, rgba.2, rgba.3);
                canvas.fill_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.width as f32,
                    rect.height as f32,
                );
            }
            PaintCommand::Text { rect, text, rgba } => {
                if !intersects_viewport(rect, width, height) {
                    continue;
                }
                let x = rect.x as f32;
                let mut y = rect.y as f32;
                let run_width =
                    (text.chars().count() as f32 * 8.0).min((width as f32 - x.max(0.0)).max(8.0));
                let run_height = 18.0;
                for _ in 0..80 {
                    let overlaps = occupied.iter().any(|(ox, oy, ow, oh)| {
                        let overlap_x = (x + run_width).min(ox + ow) - x.max(*ox);
                        let overlap_y = (y + run_height).min(oy + oh) - y.max(*oy);
                        overlap_x > run_width * 0.25 && overlap_y > 1.0
                    });
                    if !overlaps {
                        break;
                    }
                    y += 18.0;
                }
                occupied.push((x, y, run_width, run_height));
                canvas.set_fill_color(rgba.0, rgba.1, rgba.2, rgba.3);
                canvas.fill_text(text, x, y + 16.0);
            }
        }
    }
    // Draw complete.
    let png = canvas.to_png_bytes_fast();
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{style_resolver, Viewport};

    #[test]
    fn preview_rasterizes_background_at_requested_size() {
        let commands = [PaintCommand::Background {
            rect: DOMRect::new(2.0, 3.0, 10.0, 8.0),
            rgba: (255, 0, 0, 1.0),
        }];
        let png = rasterize_preview(&commands, 32, 24).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (32, 24));
        assert_eq!(image.get_pixel(4, 5).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(0, 0).0, [255, 255, 255, 255]);
    }

    #[test]
    fn overlapping_text_runs_are_spread_out() {
        let commands: Vec<PaintCommand> = ["Salut!", "promoveaza mai inteligent", "close"]
            .iter()
            .map(|text| PaintCommand::Text {
                rect: DOMRect::new(8.0, 100.0, 200.0, 4.0),
                text: (*text).to_string(),
                rgba: (0, 0, 0, 1.0),
            })
            .collect();
        let png = rasterize_preview(&commands, 320, 200).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        // Three runs stacked: each occupies one 16px line starting at y=100.
        let dark_rows: Vec<u32> = (0..200)
            .filter(|y| (0..320).any(|x| image.get_pixel(x, *y).0[0] < 200))
            .collect();
        assert!(!dark_rows.is_empty(), "text must be drawn");
        let first = dark_rows[0];
        let last = *dark_rows.last().unwrap();
        assert!(
            last - first > 24,
            "runs were drawn on top of each other: rows {first}..{last}"
        );
    }

    #[test]
    fn display_list_contains_visible_styled_content() {
        let dom = crate::html_parser::parse_html(
            "<div class='box'>Hello<span style='display:none'>Hidden</span></div>",
        );
        let styles = style_resolver::resolve_styles(
            &dom,
            &[".box { background-color: red; color: blue; width: 120px; height: 40px }".into()],
        );
        let mut layout = LayoutEngine::new(Viewport::new(800.0, 600.0));
        let commands = build_display_list(&dom, &styles, &mut layout);
        assert!(commands.iter().any(|command| matches!(
            command,
            PaintCommand::Background {
                rgba: (255, 0, 0, _),
                ..
            }
        )));
        assert!(commands.iter().any(|command| matches!(command, PaintCommand::Text { text, rgba: (0, 0, 255, _), .. } if text == "Hello")));
        assert!(!commands
            .iter()
            .any(|command| matches!(command, PaintCommand::Text { text, .. } if text == "Hidden")));
    }
}
