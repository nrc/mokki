//! Everything there is to say about one span or event, for `detail` to list.

use jiff::Timestamp;

use crate::{
    cmd::{
        Column,
        args::Symbol,
        predicate::{Atom, Predicate, Range},
    },
    data::{
        display::{ColumnValue, field_value, time_range},
        equivalence::Equivalences,
        model::{Model, SpanId},
    },
    session::{CurrentSelection, tree},
};

#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    /// The ids of the spans from the root down to a span, as they are drawn.
    /// Empty for an event.
    pub path: Vec<String>,
    /// The columns which are not empty, the message first.
    pub columns: Vec<Value>,
    /// What is inside a span, however deep, in the order drawn: a span's
    /// events and then the spans inside it, as the spans view has them.
    pub inside: Vec<Inside>,
    /// Without the message, where that is one of the columns.
    pub fields: Vec<Value>,
    /// The span it is directly in.
    pub parent: Option<SpanId>,
}

/// What is in one column, or field.
#[derive(Debug, Clone, PartialEq)]
pub struct Value {
    pub column: Column,
    /// As the main panel draws it.
    pub text: String,
    /// The comparison a filter asks for the value with. `None` for the span,
    /// which is asked for by its path and not by what is drawn.
    pub test: Option<Predicate>,
}

impl Value {
    fn new(column: Column, value: ColumnValue) -> Value {
        let text = column.stringify(value.reborrow());
        let (op, literal) = match value {
            // Compared with a date, a timestamp is an instant and not a day.
            _ if column == Column::Date => (Symbol::Contains, Atom::String(text.clone())),
            // In full, where what is drawn is cut to the microsecond.
            ColumnValue::Timestamp(t) => (Symbol::EqEq, Atom::String(t.to_string())),
            ColumnValue::Number(n) => (Symbol::EqEq, Atom::Number(n)),
            // Text is compared with the name of a thread and a number with
            // its id.
            ColumnValue::Thread(thread) => match (&thread.name, thread.id) {
                (None, Some(id)) => (Symbol::EqEq, Atom::Number(id.into())),
                _ => (Symbol::EqEq, Atom::String(text.clone())),
            },
            ColumnValue::String(_) | ColumnValue::Level(_) => {
                (Symbol::EqEq, Atom::String(text.clone()))
            }
        };
        let test = (column != Column::Span).then(|| {
            Predicate::binary(
                Predicate::column(column.clone()),
                op,
                Predicate::Atom(literal),
            )
        });
        Value { column, text, test }
    }

    /// The time of a span, from its first event to its last.
    fn times(first: Timestamp, last: Timestamp) -> Value {
        let end = |t: Timestamp| Box::new(Atom::String(t.to_string()));
        let range = Atom::Range(Range {
            start: end(first),
            end: end(last),
            inclusive: true,
        });
        Value {
            column: Column::Time,
            text: time_range(first, last),
            test: Some(Predicate::binary(
                Predicate::column(Column::Time),
                Symbol::Within,
                Predicate::Atom(range),
            )),
        }
    }
}

/// A span or event inside the span a [`Detail`] is of.
#[derive(Debug, Clone, PartialEq)]
pub struct Inside {
    pub item: CurrentSelection,
    /// The tree drawn in front of it.
    pub tree: String,
    /// A span's name or an event's message, if it has one.
    pub text: Option<String>,
}

impl Detail {
    /// `None` where `item` is from a model since replaced by a shorter one.
    pub fn new(model: &Model, item: CurrentSelection) -> Option<Detail> {
        let equivalences = Equivalences::default();
        let others = Column::ALL.into_iter().filter(|c| *c != Column::Message);
        let columns = std::iter::once(Column::Message).chain(others);
        let mut path = Vec::new();
        let mut inside = Vec::new();
        let (columns, fields, parent): (Vec<Value>, _, _) = match item {
            CurrentSelection::Event(id) => {
                let event = model.events().get(id.index())?;
                let columns = columns
                    .filter_map(|c| {
                        Some(Value::new(c.clone(), c.value(event, model, &equivalences)?))
                    })
                    .collect();
                (columns, &event.fields, event.span)
            }
            CurrentSelection::Span(id) => {
                let span = model.spans().get(id.index())?;
                path = std::iter::successors(Some(span), |s| Some(model.span(s.parent()?)))
                    .map(|s| model.drawn_id(s).to_owned())
                    .collect();
                path.reverse();
                push_inside(model, id, "", &mut inside);
                let columns = columns
                    .filter_map(|c| match (&c, span.first_time(), span.last_time()) {
                        (Column::Time, Some(first), Some(last)) if first != last => {
                            Some(Value::times(first, last))
                        }
                        _ => Some(Value::new(c.clone(), c.span_value(span, &equivalences)?)),
                    })
                    .collect();
                (columns, &span.fields, span.parent())
            }
        };
        let columns: Vec<Value> = columns.into_iter().filter(|v| !v.text.is_empty()).collect();
        let has_message = columns.iter().any(|v| v.column == Column::Message);
        Some(Detail {
            path,
            fields: fields
                .iter()
                .flatten()
                .filter(|(name, _)| name != "message" || !has_message)
                .map(|(name, value)| Value::new(Column::Field(name.clone()), field_value(value)))
                .collect(),
            columns,
            inside,
            parent,
        })
    }
}

/// Add what is inside the span `id`, with `rails` in front of each branch.
fn push_inside(model: &Model, id: SpanId, rails: &str, out: &mut Vec<Inside>) {
    let span = model.span(id);
    let events = span.events().iter().map(|&e| CurrentSelection::Event(e));
    let spans = span.children().iter().map(|&s| CurrentSelection::Span(s));
    let count = span.events().len() + span.children().len();
    for (i, item) in events.chain(spans).enumerate() {
        let last = i + 1 == count;
        let text = match item {
            CurrentSelection::Event(e) => model.event_message(e),
            CurrentSelection::Span(s) => Some(model.span(s).name.as_str()),
        };
        out.push(Inside {
            item,
            tree: format!("{rails}{}", tree::branch(last)),
            text: text.map(str::to_owned),
        });
        if let CurrentSelection::Span(child) = item {
            push_inside(model, child, &format!("{rails}{}", tree::rail(last)), out);
        }
    }
}
