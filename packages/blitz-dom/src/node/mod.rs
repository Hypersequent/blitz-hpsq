#![allow(clippy::module_inception)]

mod attributes;
mod element;
mod node;

pub use attributes::{Attribute, Attributes};
// pdfmadness: parent font metrics for inline alignment.
pub(crate) use element::Strut;
pub use element::{
    BackgroundImageData, CanvasData, ElementData, ImageData, ListItemLayout,
    ListItemLayoutPosition, Marker, RasterImageData, SpecialElementData, SpecialElementType,
    Status, TextBrush, TextInputData, TextLayout,
};
pub use node::*;
