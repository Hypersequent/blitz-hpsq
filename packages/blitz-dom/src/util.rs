use crate::node::{Node, NodeData};
use color::{AlphaColor, Srgb};
use style::color::AbsoluteColor;

pub type Color = AlphaColor<Srgb>;

#[cfg(feature = "svg")]
use std::sync::{Arc, LazyLock};
#[cfg(feature = "svg")]
use usvg::fontdb;
#[cfg(feature = "svg")]
pub(crate) static FONT_DB: LazyLock<Arc<fontdb::Database>> = LazyLock::new(|| {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

#[derive(Clone, Debug)]
pub enum ImageType {
    Image,
    Background(usize),
}

/// A point
#[derive(Clone, Debug, Copy, Eq, PartialEq)]
pub struct Point<T> {
    /// The x coordinate
    pub x: T,
    /// The y coordinate
    pub y: T,
}

impl Point<f64> {
    pub const ZERO: Self = Point { x: 0.0, y: 0.0 };
}

// Debug print an RcDom
pub fn walk_tree(indent: usize, node: &Node) {
    // Skip all-whitespace text nodes entirely
    if let NodeData::Text(data) = &node.data {
        if data.content.chars().all(|c| c.is_ascii_whitespace()) {
            return;
        }
    }

    print!("{}", " ".repeat(indent));
    let id = node.id;
    match &node.data {
        NodeData::Document => println!("#Document {id}"),

        NodeData::Text(data) => {
            if data.content.chars().all(|c| c.is_ascii_whitespace()) {
                println!("{id} #text: <whitespace>");
            } else {
                let content = data.content.trim();
                if content.len() > 10 {
                    println!(
                        "#text {id}: {}...",
                        content
                            .split_at(content.char_indices().take(10).last().unwrap().0)
                            .0
                            .escape_default()
                    )
                } else {
                    println!("#text {id}: {}", data.content.trim().escape_default())
                }
            }
        }

        NodeData::Comment => println!("<!-- COMMENT {id} -->"),

        NodeData::AnonymousBlock(_) => println!("{id} AnonymousBlock"),

        NodeData::Element(data) => {
            print!("<{} {id}", data.name.local);
            for attr in data.attrs.iter() {
                print!(" {}=\"{}\"", attr.name.local, attr.value);
            }
            if !node.children.is_empty() {
                println!(">");
            } else {
                println!("/>");
            }
        } // NodeData::Doctype {
          //     ref name,
          //     ref public_id,
          //     ref system_id,
          // } => println!("<!DOCTYPE {} \"{}\" \"{}\">", name, public_id, system_id),
          // NodeData::ProcessingInstruction { .. } => unreachable!(),
    }

    if !node.children.is_empty() {
        for child_id in node.children.iter() {
            walk_tree(indent + 2, node.with(*child_id));
        }

        if let NodeData::Element(data) = &node.data {
            println!("{}</{}>", " ".repeat(indent), data.name.local);
        }
    }
}

/// Fonts supplied by the embedder for text inside SVG, with the database
/// built from them. Without this, SVG text only ever sees system fonts, and
/// where there are none (wasm32-unknown-unknown) it is dropped.
#[cfg(feature = "svg")]
#[allow(clippy::type_complexity)]
static SVG_FONTS: std::sync::RwLock<Option<(Vec<Arc<Vec<u8>>>, Arc<fontdb::Database>)>> =
    std::sync::RwLock::new(None);

/// Make `fonts` available to text in SVG, in addition to system fonts.
///
/// Cheap to call repeatedly with the same fonts: the database is rebuilt
/// only when the list changes.
#[cfg(feature = "svg")]
pub fn set_svg_fonts(fonts: &[Arc<Vec<u8>>]) {
    if let Ok(current) = SVG_FONTS.read() {
        if let Some((have, _)) = current.as_ref() {
            if have.len() == fonts.len() && have.iter().zip(fonts).all(|(a, b)| Arc::ptr_eq(a, b)) {
                return;
            }
        }
    }
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let system_faces = db.len();
    for data in fonts {
        db.load_font_data((**data).clone());
    }
    if system_faces == 0 {
        // No system fonts: point the generic families at the supplied fonts,
        // otherwise they name fonts (Arial, Times New Roman, ...) that are
        // not there.
        let mut sans: Option<String> = None;
        let mut serif: Option<String> = None;
        let mut mono: Option<String> = None;
        for face in db.faces() {
            let Some((name, _)) = face.families.first() else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let slot = if face.monospaced || lower.contains("mono") || lower.contains("courier") {
                &mut mono
            } else if lower.contains("serif") && !lower.contains("sans") {
                &mut serif
            } else {
                &mut sans
            };
            if slot.is_none() {
                *slot = Some(name.clone());
            }
        }
        let any = sans.clone().or_else(|| serif.clone()).or_else(|| mono.clone());
        if let Some(any) = any {
            let sans = sans.unwrap_or_else(|| any.clone());
            db.set_serif_family(serif.unwrap_or_else(|| sans.clone()));
            db.set_monospace_family(mono.unwrap_or_else(|| sans.clone()));
            db.set_cursive_family(sans.clone());
            db.set_fantasy_family(sans.clone());
            db.set_sans_serif_family(sans);
        }
    }
    if let Ok(mut current) = SVG_FONTS.write() {
        *current = Some((fonts.to_vec(), Arc::new(db)));
    }
}

#[cfg(feature = "svg")]
// pdfmadness: registered SVG pictures use the same fonts as inline SVG.
pub fn svg_fontdb() -> Arc<fontdb::Database> {
    SVG_FONTS
        .read()
        .ok()
        .and_then(|current| current.as_ref().map(|(_, db)| Arc::clone(db)))
        .unwrap_or_else(|| Arc::clone(&*FONT_DB))
}

#[cfg(feature = "svg")]
pub(crate) fn parse_svg(source: &[u8]) -> Result<usvg::Tree, usvg::Error> {
    let fontdb = svg_fontdb();
    let options = usvg::Options {
        fontdb,
        ..Default::default()
    };

    let tree = usvg::Tree::from_data(source, &options)?;
    Ok(tree)
}

pub trait ToColorColor {
    /// Converts a color into the `AlphaColor<Srgb>` type from the `color` crate
    fn as_color_color(&self) -> Color;
}
impl ToColorColor for AbsoluteColor {
    fn as_color_color(&self) -> Color {
        Color::new(
            *self
                .to_color_space(style::color::ColorSpace::Srgb)
                .raw_components(),
        )
    }
}

/// Creates an markup5ever::QualName.
/// Given a local name and an optional namespace
#[macro_export]
macro_rules! qual_name {
    ($local:tt $(, $ns:ident)?) => {
        $crate::QualName {
            prefix: None,
            ns: $crate::ns!($($ns)?),
            local: $crate::local_name!($local),
        }
    };
}
