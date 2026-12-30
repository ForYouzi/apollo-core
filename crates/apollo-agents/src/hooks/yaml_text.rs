//! What YAML says, to check an edit of its text: everything else has to be as it was.

use yaml_rust2::parser::{Event, EventReceiver, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

/// A value with its anchor and tag. An alias stays an alias, so what it leads to counts once.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Node {
    /// A text or an alias.
    Word(Event),
    List(Event, Vec<Node>),
    Table(Event, Vec<(Node, Node)>),
}

struct Events(Vec<Event>);

impl EventReceiver for Events {
    fn on_event(&mut self, event: Event) {
        self.0.push(event);
    }
}

/// What the text says; `None` for one that says nothing. The error names the line.
pub(super) fn read(text: &str) -> Result<Option<Node>, String> {
    let mut events = Events(Vec::new());
    let mut parser = Parser::new_from_str(text);
    parser.load(&mut events, true).map_err(|error| {
        let at = error.marker();
        format!("line {}: {}", at.line(), error.info())
    })?;
    let documents = events.0.iter().filter(|event| matches!(event, Event::DocumentStart)).count();
    if documents > 1 {
        return Err("it has several documents".to_owned());
    }
    Ok(tree(events.0))
}

/// The one value of these events.
fn tree(events: Vec<Event>) -> Option<Node> {
    // What is open, and what is in it so far.
    let mut open: Vec<(Event, Vec<Node>)> = Vec::new();
    let mut whole = None;
    for event in events {
        let done = match event {
            Event::Scalar(..) | Event::Alias(_) => Node::Word(event),
            Event::SequenceStart(..) | Event::MappingStart(..) => {
                open.push((event, Vec::new()));
                continue;
            }
            Event::SequenceEnd => {
                let (start, nodes) = open.pop()?;
                Node::List(start, nodes)
            }
            Event::MappingEnd => {
                let (start, nodes) = open.pop()?;
                let mut nodes = nodes.into_iter();
                let mut pairs = Vec::new();
                while let (Some(key), Some(value)) = (nodes.next(), nodes.next()) {
                    pairs.push((key, value));
                }
                Node::Table(start, pairs)
            }
            _ => continue,
        };
        match open.last_mut() {
            Some((_, nodes)) => nodes.push(done),
            None => whole = Some(done),
        }
    }
    whole
}

const NO_TAG: Option<Tag> = None;

impl Node {
    pub(super) fn word(text: &str) -> Self {
        Self::Word(Event::Scalar(text.to_owned(), TScalarStyle::Plain, 0, NO_TAG))
    }

    pub(super) fn list(nodes: Vec<Self>) -> Self {
        Self::List(Event::SequenceStart(0, NO_TAG), nodes)
    }

    pub(super) fn table(pairs: Vec<(Self, Self)>) -> Self {
        Self::Table(Event::MappingStart(0, NO_TAG), pairs)
    }

    pub(super) fn is(&self, text: &str) -> bool {
        matches!(self, Self::Word(Event::Scalar(own, ..)) if own == text)
    }

    /// A key with nothing behind it.
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Word(Event::Scalar(own, TScalarStyle::Plain, 0, None)) if own.is_empty() || own == "~")
    }
}
