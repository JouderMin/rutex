use crate::{Glue, OrderedGlue, Scaled};

/// A resolved glyph with its font instance and TFM metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphNode {
    /// Character code in the font encoding.
    pub code: u8,
    /// Zero-based font catalog index.
    pub font: u32,
    /// Requested font size.
    pub size: Scaled,
    /// Horizontal advance width.
    pub width: Scaled,
    /// Extent above the baseline.
    pub height: Scaled,
    /// Extent below the baseline.
    pub depth: Scaled,
    /// Italic correction recommended for the glyph.
    pub italic_correction: Scaled,
    /// Vertical baseline displacement.
    pub shift: Scaled,
}

/// The kind of box node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxKind {
    /// An `\hbox`.
    Horizontal,
    /// A `\vbox`.
    Vertical,
    /// A `\vtop`.
    VerticalTop,
    /// A `\vcenter` inside math mode.
    VerticalCenter,
}

impl BoxKind {
    /// Returns whether this kind is a horizontal box.
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal)
    }

    /// Returns whether this kind is a vertical box.
    pub const fn is_vertical(self) -> bool {
        !self.is_horizontal()
    }
}

/// Alignment strategy used when repeating a box or rule inside leaders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderKind {
    /// Repeat from the leading edge, leaving excess at the end.
    Leaders,
    /// Center full copies and split excess space at both ends.
    Cleaders,
    /// Distribute excess space evenly between copies.
    Xleaders,
}

/// A repeating box or rule controlled by adjustable glue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderNode {
    /// Glue whose adjusted width is filled by the repeated pattern.
    pub glue: OrderedGlue,
    /// How leftover space is distributed between pattern copies.
    pub kind: LeaderKind,
    /// One copy of the repeated material.
    pub pattern: Box<Node>,
}

/// A materialized box with its dimensions and child nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxNode {
    /// Box construction mode.
    pub kind: BoxKind,
    /// Natural width in scaled points.
    pub width: Scaled,
    /// Extent above the reference baseline.
    pub height: Scaled,
    /// Extent below the reference baseline.
    pub depth: Scaled,
    /// Baseline displacement for raised or lowered boxes.
    pub shift: Scaled,
    /// Horizontal offset used by positioned boxes.
    pub x_offset: Scaled,
    /// Horizontal advance used when this box appears in a horizontal list.
    pub advance: Scaled,
    /// Child list in box order.
    pub list: NodeList,
}

/// A TeX-style list of execution nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeList {
    nodes: Vec<Node>,
}

impl NodeList {
    /// Creates an empty node list.
    pub const fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Creates a node list from existing nodes.
    pub fn from_nodes(nodes: Vec<Node>) -> Self {
        Self { nodes }
    }

    /// Appends one node.
    pub fn push(&mut self, node: Node) {
        self.nodes.push(node);
    }

    /// Returns the number of nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns whether the list is empty.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Iterates over nodes in list order.
    pub fn iter(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter()
    }

    /// Returns the underlying node slice.
    pub fn as_slice(&self) -> &[Node] {
        &self.nodes
    }

    /// Consumes the list and returns its node vector without copying.
    pub fn into_vec(self) -> Vec<Node> {
        self.nodes
    }

    /// Formats the list as an indented diagnostic tree.
    pub fn describe(&self) -> String {
        let mut output = String::new();
        format_node_list(self, 0, &mut output);
        output
    }
}

impl IntoIterator for NodeList {
    type Item = Node;
    type IntoIter = std::vec::IntoIter<Node>;

    fn into_iter(self) -> Self::IntoIter {
        self.nodes.into_iter()
    }
}

impl<'a> IntoIterator for &'a NodeList {
    type Item = &'a Node;
    type IntoIter = std::slice::Iter<'a, Node>;

    fn into_iter(self) -> Self::IntoIter {
        self.nodes.iter()
    }
}

/// One node in a TeX-style horizontal or vertical list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// A character before font shaping.
    Character(char),
    /// A glyph after font shaping.
    Glyph(Box<GlyphNode>),
    /// Collapsible interword space with the normal space factor.
    Space,
    /// Collapsible interword space with an explicit space factor.
    SpaceFactor(i32),
    /// Adjustable glue.
    Glue(Glue),
    /// Adjustable glue with explicit infinite-glue orders.
    OrderedGlue(OrderedGlue),
    /// Rigid horizontal or vertical adjustment.
    Kern(Scaled),
    /// Break cost at this position.
    Penalty(i32),
    /// Filled rule with its three TeX dimensions.
    Rule {
        /// Rule width.
        width: Scaled,
        /// Extent above the baseline.
        height: Scaled,
        /// Extent below the baseline.
        depth: Scaled,
    },
    /// A materialized box.
    Box(Box<BoxNode>),
    /// A mark node carrying a class and textual payload.
    Mark {
        /// Mark class from 0 to 32767.
        class: u16,
        /// Mark payload.
        value: String,
    },
    /// An insertion node.
    Insert {
        /// Insertion class.
        class: u8,
        /// Inserted list.
        list: Box<NodeList>,
    },
    /// A vertical adjustment attached to a paragraph line.
    Adjustment(Box<NodeList>),
    /// A discretionary break with its three alternatives.
    Discretionary {
        /// Nodes emitted before a break.
        pre_break: Box<NodeList>,
        /// Nodes emitted after a break.
        post_break: Box<NodeList>,
        /// Nodes emitted when no break occurs.
        no_break: Box<NodeList>,
    },
    /// Repeating box or rule material.
    Leader(Box<LeaderNode>),
    /// A driver-specific special instruction.
    Special(Vec<u8>),
    /// An output-time file or driver instruction carried through boxes.
    Whatsit(Box<Whatsit>),
}

/// A non-printing instruction retained in a node list until output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whatsit {
    /// A driver-specific special instruction.
    Special(Vec<u8>),
    /// Opens an output stream when the containing page is shipped.
    OpenOut {
        /// TeX output stream number (0 through 15).
        stream: i8,
        /// Destination path selected when the command was scanned.
        path: String,
    },
    /// Writes one expanded line when the containing page is shipped.
    Write {
        /// TeX output stream number, including terminal and log streams.
        stream: i8,
        /// Expanded bytes, without an implicit trailing newline.
        bytes: Vec<u8>,
    },
    /// Closes an output stream when the containing page is shipped.
    CloseOut {
        /// TeX output stream number (0 through 15).
        stream: i8,
    },
}

fn format_node_list(list: &NodeList, indent: usize, output: &mut String) {
    let padding = "  ".repeat(indent);
    if list.is_empty() {
        output.push_str(&padding);
        output.push_str("(empty)\n");
        return;
    }
    for node in &list.nodes {
        output.push_str(&padding);
        match node {
            Node::Character(character) => output.push_str(&format!("char {character:?}\n")),
            Node::Glyph(glyph) => output.push_str(&format!(
                "glyph font={} code={} width={}sp height={}sp depth={}sp\n",
                glyph.font,
                glyph.code,
                glyph.width.raw(),
                glyph.height.raw(),
                glyph.depth.raw()
            )),
            Node::Space => output.push_str("space\n"),
            Node::SpaceFactor(factor) => output.push_str(&format!("space factor={factor}\n")),
            Node::Glue(glue) => output.push_str(&format!(
                "glue width={}sp stretch={}sp shrink={}sp\n",
                glue.width.raw(),
                glue.stretch.raw(),
                glue.shrink.raw()
            )),
            Node::OrderedGlue(glue) => output.push_str(&format!(
                "glue width={}sp stretch={}sp shrink={}sp\n",
                glue.width.raw(),
                glue.stretch.raw(),
                glue.shrink.raw()
            )),
            Node::Kern(width) => output.push_str(&format!("kern {}sp\n", width.raw())),
            Node::Penalty(value) => output.push_str(&format!("penalty {value}\n")),
            Node::Rule {
                width,
                height,
                depth,
            } => output.push_str(&format!(
                "rule width={}sp height={}sp depth={}sp\n",
                width.raw(),
                height.raw(),
                depth.raw()
            )),
            Node::Box(boxed) => {
                output.push_str(&format!(
                    "box {:?} width={}sp height={}sp depth={}sp\n",
                    boxed.kind,
                    boxed.width.raw(),
                    boxed.height.raw(),
                    boxed.depth.raw()
                ));
                format_node_list(&boxed.list, indent + 1, output);
            }
            Node::Mark { class, value } => {
                output.push_str(&format!("mark {class} {value:?}\n"));
            }
            Node::Insert { class, list } => {
                output.push_str(&format!("insert {class}\n"));
                format_node_list(list, indent + 1, output);
            }
            Node::Adjustment(list) => {
                output.push_str("adjustment\n");
                format_node_list(list, indent + 1, output);
            }
            Node::Discretionary {
                pre_break,
                post_break,
                no_break,
            } => {
                output.push_str("discretionary\n");
                output.push_str(&format!("{padding}  pre-break\n"));
                format_node_list(pre_break, indent + 2, output);
                output.push_str(&format!("{padding}  post-break\n"));
                format_node_list(post_break, indent + 2, output);
                output.push_str(&format!("{padding}  no-break\n"));
                format_node_list(no_break, indent + 2, output);
            }
            Node::Leader(leader) => {
                output.push_str(&format!(
                    "leader {:?} width={}sp stretch={}sp shrink={}sp\n",
                    leader.kind,
                    leader.glue.width.raw(),
                    leader.glue.stretch.raw(),
                    leader.glue.shrink.raw()
                ));
            }
            Node::Special(bytes) => {
                output.push_str(&format!("special {} bytes\n", bytes.len()));
            }
            Node::Whatsit(whatsit) => match whatsit.as_ref() {
                Whatsit::Special(bytes) => {
                    output.push_str(&format!("special {} bytes\n", bytes.len()));
                }
                Whatsit::OpenOut { stream, path } => {
                    output.push_str(&format!("openout {stream} {path}\n"));
                }
                Whatsit::Write { stream, bytes } => {
                    output.push_str(&format!("write {stream} {} bytes\n", bytes.len()));
                }
                Whatsit::CloseOut { stream } => {
                    output.push_str(&format!("closeout {stream}\n"));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_list_preserves_order_and_nested_boxes() {
        let mut inner = NodeList::new();
        inner.push(Node::Character('A'));
        inner.push(Node::Glue(Glue::fixed(Scaled::from_sp(100))));
        let boxed = BoxNode {
            kind: BoxKind::Horizontal,
            width: Scaled::from_sp(100),
            height: Scaled::ZERO,
            depth: Scaled::ZERO,
            shift: Scaled::ZERO,
            x_offset: Scaled::ZERO,
            advance: Scaled::from_sp(100),
            list: inner,
        };
        let mut outer = NodeList::new();
        outer.push(Node::Box(Box::new(boxed)));
        outer.push(Node::Penalty(10_000));

        assert_eq!(outer.len(), 2);
        assert!(matches!(outer.iter().next(), Some(Node::Box(_))));
        assert_eq!(outer.as_slice()[1], Node::Penalty(10_000));
        assert!(std::mem::size_of::<Node>() <= 40);
        assert!(outer.describe().contains("box Horizontal"));
    }
}
