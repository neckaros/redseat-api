//! The form that writes a page parser ([`ParserForm`]), beside the page it is tried on:
//! under each selector, what it finds there now. An app draws [`ParserFormView`], says what
//! the user writes by the key of its row, and asks the page ([`ParserForm::try_script`])
//! once they stop typing.

use super::{
    PageCapture, PageParser, ParserField, ParserTried, Selector, SelectorTried, UrlReplacement,
};

/// The method of an XPath selector, as the parsers' files name it.
const XPATH: &str = "xpath";
/// The values told of those a selector finds.
const TOLD: usize = 5;

/// What each field is called, in the form's order, and what it is for.
const FIELDS: [(ParserField, &str, Option<&str>); 8] = [
    (
        ParserField::Files,
        "Albums",
        Some("Each selector finds the pictures of an album."),
    ),
    (ParserField::Description, "Description", None),
    (ParserField::Person, "People", None),
    (ParserField::Tags, "Tags", None),
    (ParserField::Series, "Series", None),
    (ParserField::Season, "Season", None),
    (ParserField::Episode, "Episode", None),
    (ParserField::Thumb, "Thumbnail", None),
];

/// A list of the form a row is added to ([`ParserForm::add`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum FormList {
    Selectors {
        field: ParserField,
    },
    /// The names every page gets.
    Fixed {
        field: ParserField,
    },
    /// The texts changed of what a selector finds, by its key.
    Changes {
        selector: u32,
    },
    Links,
    LeftOut,
}

/// A text of a row ([`ParserForm::set_text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum RowText {
    /// Its first one: a selector, a name, a text to leave out, or to change.
    Main,
    /// What a text is changed into.
    To,
    Property,
    Regex,
}

/// What a row may be told to do ([`ParserForm::set_option`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum RowOption {
    XPath,
    OwnText,
    FirstWord,
    /// Of a link's change: what it changes is a regular expression.
    Regex,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FormText {
    pub of: RowText,
    /// Said over it.
    pub label: Option<String>,
    /// Said in it while it is empty.
    pub hint: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FormOption {
    pub option: RowOption,
    pub label: String,
    pub on: bool,
}

/// What adds a row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FormAdd {
    pub to: FormList,
    pub label: String,
}

/// A text changed into another.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ChangeRow {
    pub key: u32,
    pub from: FormText,
    pub to: FormText,
    pub option: Option<FormOption>,
}

/// A name, or a text to leave out.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LineRow {
    pub key: u32,
    pub text: FormText,
}

/// What a selector finds in the page, in a line: "3 found: a, b, c".
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RowFound {
    pub text: String,
    /// The selector is at fault: the page can't read it.
    pub fault: bool,
}

/// A selector. What follows [`Self::found`] is to show once the user asks for its options.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SelectorRow {
    pub key: u32,
    pub selector: FormText,
    pub found: Option<RowFound>,
    pub texts: Vec<FormText>,
    pub options: Vec<FormOption>,
    pub changes: Vec<ChangeRow>,
    pub add: FormAdd,
}

/// A part of the form: its name, what adds to it, and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FormSection {
    pub title: String,
    pub about: Option<String>,
    pub adds: Vec<FormAdd>,
    pub selectors: Vec<SelectorRow>,
    pub changes: Vec<ChangeRow>,
    /// Said over [`Self::lines`].
    pub lines_about: Option<String>,
    pub lines: Vec<LineRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ParserFormView {
    /// "Page Parser “A site”".
    pub title: String,
    pub name: String,
    /// The addresses it reads.
    pub pattern: String,
    /// Whether it reads the open page; `None` before it is tried there.
    pub reads: Option<String>,
    pub sections: Vec<FormSection>,
    /// Why it isn't saved.
    pub error: Option<String>,
    pub saving: bool,
    /// It isn't as it was opened, or last saved: to ask before it is left.
    pub changed: bool,
}

/// What to ask the page to try the parser there ([`ParserForm::try_script`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ParserTry {
    /// To give back with the answer.
    pub number: u32,
    pub script: String,
}

/// A text the parser changes into another.
#[derive(Debug, Clone)]
struct Change {
    key: u32,
    /// As it is written: what the form doesn't show is kept.
    change: UrlReplacement,
}

#[derive(Debug, Clone)]
struct Line {
    key: u32,
    text: String,
}

#[derive(Debug, Clone)]
struct Finder {
    key: u32,
    /// As it was: what the form doesn't show is kept.
    before: Selector,
    selector: String,
    property: String,
    regex: String,
    changes: Vec<Change>,
    xpath: bool,
    own_text: bool,
    first_word: bool,
}

#[derive(Debug, Clone)]
struct Part {
    field: ParserField,
    title: &'static str,
    about: Option<&'static str>,
    finders: Vec<Finder>,
    fixed: Vec<Line>,
}

/// The keys of the rows, each its own in the whole form.
#[derive(Debug, Default)]
struct Keys(u32);

impl Keys {
    fn next(&mut self) -> u32 {
        self.0 += 1;
        self.0
    }

    fn line(&mut self, text: &str) -> Line {
        Line {
            key: self.next(),
            text: text.to_owned(),
        }
    }

    fn change(&mut self, change: UrlReplacement) -> Change {
        Change {
            key: self.next(),
            change,
        }
    }

    fn finder(&mut self, before: Selector) -> Finder {
        let changes = (before.replaces.iter().flatten())
            .map(|(from, to)| {
                self.change(UrlReplacement {
                    from: from.clone(),
                    to: to.clone(),
                    ..Default::default()
                })
            })
            .collect();
        Finder {
            key: self.next(),
            selector: before.selector.clone(),
            property: before.property.clone().unwrap_or_default(),
            regex: before.regex.clone().unwrap_or_default(),
            changes,
            xpath: before.method.as_deref() == Some(XPATH),
            own_text: before.root_only == Some(true),
            first_word: before.before_space_only == Some(true),
            before,
        }
    }
}

/// A page parser being written.
#[derive(Debug)]
pub struct ParserForm {
    before: PageParser,
    /// The form as it opened, or was last saved.
    kept: PageParser,
    name: String,
    pattern: String,
    parts: Vec<Part>,
    links: Vec<Change>,
    left_out: Vec<Line>,
    keys: Keys,
    /// The number of the last try.
    tries: u32,
    /// The form as the page is asked about it, until that try is answered.
    trying: Option<PageParser>,
    tried: Option<ParserTried>,
    /// The form as it is being saved.
    saving: Option<PageParser>,
    error: Option<String>,
}

impl ParserForm {
    pub fn new(parser: PageParser) -> ParserForm {
        let mut keys = Keys::default();
        let parts = (FIELDS.into_iter())
            .map(|(field, title, about)| Part {
                field,
                title,
                about,
                finders: (field.selectors(&parser).iter())
                    .map(|selector| keys.finder(selector.clone()))
                    .collect(),
                fixed: (field.fixed(&parser).unwrap_or_default().iter())
                    .map(|name| keys.line(name))
                    .collect(),
            })
            .collect();
        let links = (parser.url_replacements.iter())
            .map(|change| keys.change(change.clone()))
            .collect();
        let left_out = (parser.clean_text.iter())
            .map(|text| keys.line(text))
            .collect();
        let mut form = ParserForm {
            name: parser.name.clone().unwrap_or_default(),
            pattern: parser.pattern.clone(),
            parts,
            links,
            left_out,
            keys,
            tries: 0,
            trying: None,
            tried: None,
            saving: None,
            error: None,
            kept: PageParser::default(),
            before: parser,
        };
        form.kept = form.draft();
        form
    }

    /// The parser as the form has it, the rows left empty included: what each finds is told
    /// in their order.
    fn draft(&self) -> PageParser {
        let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        let lines = |lines: &[Line]| lines.iter().map(|line| line.text.clone()).collect();
        let mut parser = self.before.clone();
        parser.name = some(self.name.trim());
        parser.pattern = self.pattern.trim().to_owned();
        for part in &self.parts {
            let selectors = (part.finders.iter())
                .map(|finder| {
                    let changes: Vec<_> = (finder.changes.iter())
                        .map(|Change { change, .. }| (change.from.clone(), change.to.clone()))
                        .collect();
                    // Only "xpath" says something: another method is a CSS selector's.
                    let css = (finder.before.method.clone()).filter(|method| method != XPATH);
                    Selector {
                        selector: finder.selector.trim().to_owned(),
                        method: if finder.xpath {
                            Some(XPATH.to_owned())
                        } else {
                            css
                        },
                        property: some(finder.property.trim()),
                        root_only: finder.own_text.then_some(true),
                        // A space may be part of it.
                        regex: some(&finder.regex),
                        before_space_only: finder.first_word.then_some(true),
                        replaces: (!changes.is_empty()).then_some(changes),
                        other: finder.before.other.clone(),
                    }
                })
                .collect();
            part.field.set_selectors(&mut parser, selectors);
            part.field.set_fixed(&mut parser, lines(&part.fixed));
        }
        parser.url_replacements = (self.links.iter())
            .map(|link| link.change.clone())
            .collect();
        parser.clean_text = lines(&self.left_out);
        parser
    }

    pub fn set_name(&mut self, name: &str) {
        self.name = name.to_owned();
        self.error = None;
    }

    /// The user writes which addresses it reads.
    pub fn set_pattern(&mut self, pattern: &str) {
        self.pattern = pattern.to_owned();
        self.error = None;
    }

    /// The user writes a text of the row `key`.
    pub fn set_text(&mut self, key: u32, of: RowText, text: &str) {
        self.error = None;
        let written = match self.row(key) {
            Some(Row::Finder(finder)) => match of {
                RowText::Main => &mut finder.selector,
                RowText::Property => &mut finder.property,
                RowText::Regex => &mut finder.regex,
                RowText::To => return,
            },
            Some(Row::Change(change)) => match of {
                RowText::To => &mut change.to,
                _ => &mut change.from,
            },
            Some(Row::Line(line)) => line,
            None => return,
        };
        *written = text.to_owned();
    }

    pub fn set_option(&mut self, key: u32, option: RowOption, on: bool) {
        self.error = None;
        let set = match (self.row(key), option) {
            (Some(Row::Finder(finder)), RowOption::XPath) => &mut finder.xpath,
            (Some(Row::Finder(finder)), RowOption::OwnText) => &mut finder.own_text,
            (Some(Row::Finder(finder)), RowOption::FirstWord) => &mut finder.first_word,
            (Some(Row::Change(change)), RowOption::Regex) => &mut change.use_regex,
            _ => return,
        };
        *set = on;
    }

    /// Adds an empty row, and gives its key: the keyboard goes there.
    pub fn add(&mut self, to: FormList) -> u32 {
        let keys = &mut self.keys;
        match to {
            FormList::Selectors { field } => {
                let finder = keys.finder(Selector::default());
                if let Some(part) = self.parts.iter_mut().find(|part| part.field == field) {
                    part.finders.push(finder);
                }
            }
            FormList::Fixed { field } => {
                let line = keys.line("");
                if let Some(part) = self.parts.iter_mut().find(|part| part.field == field) {
                    part.fixed.push(line);
                }
            }
            FormList::Changes { selector } => {
                let change = keys.change(UrlReplacement::default());
                let mut finders = self.parts.iter_mut().flat_map(|part| &mut part.finders);
                if let Some(finder) = finders.find(|finder| finder.key == selector) {
                    finder.changes.push(change);
                }
            }
            FormList::Links => self.links.push(keys.change(UrlReplacement::default())),
            FormList::LeftOut => self.left_out.push(keys.line("")),
        }
        self.keys.0
    }

    /// Removes the row `key`.
    pub fn remove(&mut self, key: u32) {
        self.error = None;
        for part in &mut self.parts {
            if let Some(at) = part.finders.iter().position(|finder| finder.key == key) {
                part.finders.remove(at);
                // What was found is in the selectors' order.
                let found = (self.tried.iter_mut().flat_map(|tried| &mut tried.found))
                    .find(|(field, _)| *field == part.field);
                if let Some((_, found)) = found.filter(|(_, found)| at < found.len()) {
                    found.remove(at);
                }
            }
            for finder in &mut part.finders {
                finder.changes.retain(|change| change.key != key);
            }
            part.fixed.retain(|line| line.key != key);
        }
        self.links.retain(|change| change.key != key);
        self.left_out.retain(|line| line.key != key);
    }

    fn row(&mut self, key: u32) -> Option<Row<'_>> {
        for part in &mut self.parts {
            for finder in &mut part.finders {
                if finder.key == key {
                    return Some(Row::Finder(finder));
                }
                if let Some(change) = finder.changes.iter_mut().find(|change| change.key == key) {
                    return Some(Row::Change(&mut change.change));
                }
            }
            if let Some(line) = part.fixed.iter_mut().find(|line| line.key == key) {
                return Some(Row::Line(&mut line.text));
            }
        }
        if let Some(change) = self.links.iter_mut().find(|change| change.key == key) {
            return Some(Row::Change(&mut change.change));
        }
        let line = self.left_out.iter_mut().find(|line| line.key == key);
        line.map(|line| Row::Line(&mut line.text))
    }

    /// What to run in the page of `capture` to try the parser there; its answer goes to
    /// [`Self::tried`].
    pub fn try_script(&mut self, capture: &PageCapture) -> ParserTry {
        self.tries += 1;
        ParserTry {
            number: self.tries,
            script: capture.try_script(self.trying.insert(self.draft())),
        }
    }

    /// Takes what the page answered to the try of that `number`, `None` when it didn't.
    /// Whether the form shows otherwise: an answer to an older try, or about what the form was
    /// before, says nothing, and the form is to be tried again.
    pub fn tried(&mut self, capture: &PageCapture, number: u32, answer: Option<&str>) -> bool {
        if number != self.tries {
            return false;
        }
        let Some(parser) = (self.trying.take()).filter(|parser| *parser == self.draft()) else {
            return false;
        };
        let tried = answer.and_then(|answer| capture.tried(&parser, answer));
        let other = tried != self.tried;
        self.tried = tried;
        other
    }

    /// The page is another one: what was found was in the last, and so is an answer still to
    /// come. Whether the form shows otherwise.
    pub fn left(&mut self) -> bool {
        self.trying = None;
        self.tried.take().is_some()
    }

    /// The parser to save, without the rows left empty: it is being saved until
    /// [`Self::saved`] or [`Self::failed`]. `None` when it can't be, the form says why, or
    /// when one already is.
    pub fn save(&mut self) -> Option<PageParser> {
        if self.saving.is_some() {
            return None;
        }
        let draft = self.draft();
        let parser = without_empty(draft.clone());
        self.error = match parser.pattern.as_str() {
            "" => Some("Say which addresses it reads.".to_owned()),
            _ => parser.problem(),
        };
        if self.error.is_some() {
            return None;
        }
        self.saving = Some(draft);
        Some(parser)
    }

    /// It is saved. Whether the form is done: what was written since is not.
    pub fn saved(&mut self) -> bool {
        if let Some(saved) = self.saving.take() {
            self.kept = saved;
        }
        !self.changed()
    }

    /// It could not be saved.
    pub fn failed(&mut self, error: String) {
        self.saving = None;
        self.error = Some(error);
    }

    /// Whether it isn't as it was opened, or last saved.
    pub fn changed(&self) -> bool {
        without_empty(self.draft()) != without_empty(self.kept.clone())
    }

    pub fn view(&self) -> ParserFormView {
        let reads = |tried: &ParserTried| match tried.reads_page {
            true => "It reads the open page.",
            false => "It doesn’t read the open page.",
        };
        let name = self.before.name.as_deref().unwrap_or_default();
        let mut sections: Vec<_> = self.parts.iter().map(|part| self.section(part)).collect();
        let about = "In the links of the files: a small picture’s into the full one’s.";
        sections.push(FormSection {
            title: "Link Changes".to_owned(),
            about: (!self.links.is_empty()).then(|| about.to_owned()),
            adds: vec![adds(FormList::Links, "Change")],
            selectors: Vec::new(),
            changes: self.links.iter().map(|link| link.row(true)).collect(),
            lines_about: None,
            lines: Vec::new(),
        });
        let about = "From the description, the people and the tags.";
        sections.push(FormSection {
            title: "Text to Leave Out".to_owned(),
            about: (!self.left_out.is_empty()).then(|| about.to_owned()),
            adds: vec![adds(FormList::LeftOut, "Text")],
            selectors: Vec::new(),
            changes: Vec::new(),
            lines_about: None,
            lines: self.left_out.iter().map(|line| line.row("Text")).collect(),
        });
        ParserFormView {
            title: match name {
                "" => "Page Parser".to_owned(),
                name => format!("Page Parser “{name}”"),
            },
            name: self.name.clone(),
            pattern: self.pattern.clone(),
            reads: self.tried.as_ref().map(|tried| reads(tried).to_owned()),
            sections,
            error: self.error.clone(),
            saving: self.saving.is_some(),
            changed: self.changed(),
        }
    }

    fn section(&self, part: &Part) -> FormSection {
        let field = part.field;
        let mut to_add = Vec::new();
        if !field.single() || part.finders.is_empty() {
            to_add.push(adds(FormList::Selectors { field }, "Selector"));
        }
        if field.fixed(&self.before).is_some() {
            to_add.push(adds(FormList::Fixed { field }, "Fixed Name"));
        }
        let tried = self.tried.iter().flat_map(|tried| &tried.found);
        let found = (tried.into_iter().find(|(of, _)| *of == field))
            .map(|(_, found)| found.as_slice())
            .unwrap_or_default();
        let selectors: Vec<_> = (part.finders.iter().enumerate())
            .map(|(at, finder)| finder.row(field, found.get(at)))
            .collect();
        let any = !part.fixed.is_empty();
        FormSection {
            title: part.title.to_owned(),
            about: (part.about.filter(|_| !selectors.is_empty())).map(str::to_owned),
            adds: to_add,
            selectors,
            changes: Vec::new(),
            lines_about: any.then(|| "Given to every page:".to_owned()),
            lines: part.fixed.iter().map(|line| line.row("Name")).collect(),
        }
    }
}

enum Row<'a> {
    Finder(&'a mut Finder),
    Change(&'a mut UrlReplacement),
    Line(&'a mut String),
}

fn adds(to: FormList, label: &str) -> FormAdd {
    FormAdd {
        to,
        label: label.to_owned(),
    }
}

fn text(of: RowText, label: Option<&str>, hint: &str, text: &str) -> FormText {
    FormText {
        of,
        label: label.map(str::to_owned),
        hint: hint.to_owned(),
        text: text.to_owned(),
    }
}

fn option(option: RowOption, label: &str, on: bool) -> FormOption {
    FormOption {
        option,
        label: label.to_owned(),
        on,
    }
}

impl Line {
    fn row(&self, hint: &str) -> LineRow {
        LineRow {
            key: self.key,
            text: text(RowText::Main, None, hint, &self.text),
        }
    }
}

impl Change {
    /// Its row; `link` when it is of the files' links.
    fn row(&self, link: bool) -> ChangeRow {
        let UrlReplacement {
            from,
            to,
            use_regex,
            ..
        } = &self.change;
        ChangeRow {
            key: self.key,
            from: text(RowText::Main, None, "Text", from),
            to: text(RowText::To, None, "Replaced by", to),
            option: link.then(|| option(RowOption::Regex, "Regular Expression", *use_regex)),
        }
    }
}

impl Finder {
    fn row(&self, of: ParserField, tried: Option<&SelectorTried>) -> SelectorRow {
        // A link has neither a child's text nor words.
        let texts = !matches!(of, ParserField::Files | ParserField::Thumb);
        let mut options = vec![option(RowOption::XPath, "XPath", self.xpath)];
        if texts {
            let own_text = "Without Its Elements’ Text";
            options.push(option(RowOption::OwnText, own_text, self.own_text));
            options.push(option(
                RowOption::FirstWord,
                "First Word Only",
                self.first_word,
            ));
        }
        let kind = if self.xpath { "XPath" } else { "CSS selector" };
        let property = match of {
            ParserField::Files => "src",
            _ => "Text",
        };
        SelectorRow {
            key: self.key,
            selector: text(RowText::Main, None, kind, &self.selector),
            found: (tried.filter(|_| !self.selector.trim().is_empty())).map(told),
            texts: vec![
                text(
                    RowText::Property,
                    Some("Property or data- attribute"),
                    property,
                    &self.property,
                ),
                text(
                    RowText::Regex,
                    Some("Keep only what matches"),
                    "Regular expression with a (group)",
                    &self.regex,
                ),
            ],
            options,
            changes: self
                .changes
                .iter()
                .map(|change| change.row(false))
                .collect(),
            add: adds(FormList::Changes { selector: self.key }, "Text to Replace"),
        }
    }
}

/// What a selector finds, in a line.
fn told(tried: &SelectorTried) -> RowFound {
    let SelectorTried::Found(values) = tried else {
        return RowFound {
            text: "The page can’t read this selector.".to_owned(),
            fault: true,
        };
    };
    let more = if values.len() > TOLD { "…" } else { "" };
    let listed = values[..values.len().min(TOLD)].join(", ");
    RowFound {
        text: match values.len() {
            0 => "Finds nothing here.".to_owned(),
            1 => listed,
            count => format!("{count} found: {listed}{more}"),
        },
        fault: false,
    }
}

/// `parser` without the rows that say nothing.
fn without_empty(mut parser: PageParser) -> PageParser {
    for field in ParserField::ALL {
        let selectors = (field.selectors(&parser).iter())
            .filter(|selector| !selector.selector.trim().is_empty())
            .map(|selector| Selector {
                root_only: selector.root_only.filter(|on| *on),
                before_space_only: selector.before_space_only.filter(|on| *on),
                property: selector.property.clone().filter(|name| !name.is_empty()),
                regex: selector.regex.clone().filter(|regex| !regex.is_empty()),
                replaces: (selector.replaces.clone())
                    .map(|changes| (changes.into_iter()).filter(|(from, _)| !from.is_empty()))
                    .map(|changes| changes.collect::<Vec<_>>())
                    .filter(|changes| !changes.is_empty()),
                ..selector.clone()
            })
            .collect();
        let names = (field.fixed(&parser).unwrap_or_default().iter())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        field.set_selectors(&mut parser, selectors);
        field.set_fixed(&mut parser, names);
    }
    parser.url_replacements.retain(|link| !link.from.is_empty());
    parser.clean_text.retain(|text| !text.is_empty());
    parser
}

#[cfg(test)]
mod tests;
