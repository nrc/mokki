use crate::{
    UserError,
    cmd::{
        Command,
        args::{ParsedArg, ParsedArgKind, shown},
        cmds::{TextSidebar, placeholder_arg},
    },
    data::model::Model,
    session::{Completion, State, ViewState},
};

impl Command {
    pub const fn fields() -> Self {
        Command {
            name: "fields",
            aliases: &[],
            help: "List available custom fields.

FILTER: list only the fields whose names contain this text.

The displayed list of names are the legal inputs to the `field` helper.
",
            signature: "fields [FILTER]?",
            historic: false,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &fields,
            complete_arg: &complete_arg,
        }
    }
}

/// Nothing to offer: the argument is a piece of a name rather than a name, so
/// there is no list of them to pick from.
fn complete_arg(_model: &Model, index: usize, arg: Option<&ParsedArg>) -> Completion {
    placeholder_arg(index, arg, "<FILTER?>")
}

fn fields(
    model: &Model,
    state: State,
    mut view: ViewState,
    args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    let filter = match args.first() {
        None => None,
        Some(arg) => match &arg.kind {
            ParsedArgKind::Atom(a) => Some(a.text.as_str()),
            _ => return Err(arg.error(format!("Unexpected argument: {arg}"))),
        },
    };

    if let Some(a) = args.get(1) {
        return Err(a.error(format!("Unexpected argument: {a}")));
    }

    let found: Vec<&str> = matching(model, filter.unwrap_or("")).collect();

    let title = match filter {
        None => "Fields".to_owned(),
        Some(filter) => format!("Fields >> `{}`", shown(filter)),
    };

    let text = match (found.is_empty(), filter) {
        (false, _) => found
            .iter()
            .map(|f| shown(f))
            .collect::<Vec<_>>()
            .join("\n"),
        (true, None) => "No fields.".to_owned(),
        (true, Some(filter)) => format!("No fields containing `{}`.", shown(filter)),
    };
    view.show_sidebar(Box::new(TextSidebar::new(title, text)));

    Ok((state, view))
}

/// The field names which hold `filter`, in the order the model keeps them --
/// which is alphabetical, so the list reads the same however the events
/// arrived.
fn matching<'a>(model: &'a Model, filter: &'a str) -> impl Iterator<Item = &'a str> {
    model
        .field_names()
        .iter()
        .map(String::as_str)
        .filter(move |name| name.contains(filter))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cmd::args::parse_args, data::display::Data, data::json, input::InputSource};

    /// A model over three events carrying four fields between them, one of
    /// which two of them share.
    fn model() -> Model {
        [
            r#"{"level":"INFO","fields":{"message":"a","count":3,"route":"/api"}}"#,
            r#"{"level":"INFO","fields":{"message":"b","route":"/health"}}"#,
            r#"{"level":"INFO","fields":{"message":"c","elapsed_ms":1.5}}"#,
        ]
        .iter()
        .map(|line| serde_json::from_str::<json::Event>(line).unwrap())
        .collect()
    }

    /// The side bar a line puts up, as `(title, text)`.
    fn listed(model: &Model, args: &str) -> (String, String) {
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        let (_, view) = fields(
            model,
            State::default(),
            view_state,
            parse_args(args).expect("the arguments parse"),
        )
        .expect("`fields` ran");
        let sidebar = view.side_bar.expect("`fields` shows a side bar");
        (sidebar.title(), sidebar.display())
    }

    #[test]
    fn the_fields_are_listed_one_to_a_line_in_alphabetical_order() {
        // Alphabetical however the events arrived, and once each however many
        // events carry the same field.
        assert_eq!(
            listed(&model(), ""),
            (
                "Fields".to_owned(),
                "count\nelapsed_ms\nmessage\nroute".to_owned()
            )
        );
    }

    #[test]
    fn a_model_with_no_fields_says_so_rather_than_showing_an_empty_panel() {
        // Which is what an input still starting up looks like, so it has to
        // read as an answer and not as a panel which failed to fill.
        assert_eq!(
            listed(&Model::new(), ""),
            ("Fields".to_owned(), "No fields.".to_owned())
        );
        assert_eq!(
            listed(&Model::new(), "oo"),
            (
                "Fields matching `oo`".to_owned(),
                "No fields matching `oo`.".to_owned()
            )
        );
    }

    #[test]
    fn an_argument_keeps_the_fields_whose_names_hold_it() {
        // Held anywhere in the name, not only at the front: the argument is
        // for finding a field whose name is half remembered.
        assert_eq!(
            listed(&model(), "ut"),
            ("Fields matching `ut`".to_owned(), "route".to_owned())
        );
        assert_eq!(
            listed(&model(), "e").1,
            "elapsed_ms\nmessage\nroute".to_owned()
        );
        // A name nothing holds is an answer of its own rather than an empty
        // panel.
        assert_eq!(
            listed(&model(), "nonesuch").1,
            "No fields matching `nonesuch`."
        );
        // Quoting is how to ask about a name with a space in it, so the
        // quotes are all that is left of the quoting.
        assert_eq!(listed(&model(), "'elapsed_ms'").1, "elapsed_ms");
    }

    #[test]
    fn a_filter_is_shown_with_its_escapes_written_back() {
        // The panel is a list with one field to a line, so a newline in the
        // filter would put a line in it which is not a field.
        assert_eq!(
            listed(&model(), r"'a\nb'"),
            (
                r"Fields matching `a\nb`".to_owned(),
                r"No fields matching `a\nb`.".to_owned()
            )
        );
    }

    #[test]
    fn anything_but_one_atom_is_an_error() {
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        let Err(error) = fields(
            &model(),
            State::default(),
            view_state,
            parse_args("(a b)").unwrap(),
        ) else {
            panic!("a group is no filter");
        };
        assert!(error.message().starts_with("Unexpected argument"));

        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        let Err(error) = fields(
            &model(),
            State::default(),
            view_state,
            parse_args("a b").unwrap(),
        ) else {
            panic!("`fields` takes one filter");
        };
        assert_eq!(error.message(), "Unexpected argument: atomic argument: `b`");
    }

    #[test]
    fn the_argument_is_a_placeholder_rather_than_a_list_to_pick_from() {
        // A piece of a name is not a name, so there is nothing to offer: what
        // comes back is the shape of what belongs there.
        assert_eq!(
            complete_arg(&model(), 0, None),
            Completion::Placeholder("<FILTER?>".to_owned(), 9)
        );
        let args = parse_args("ut").unwrap();
        assert_eq!(complete_arg(&model(), 0, args.first()), Completion::None);
        assert_eq!(complete_arg(&model(), 1, None), Completion::None);
    }
}
