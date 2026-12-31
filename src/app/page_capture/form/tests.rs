use serde_json::json;

use super::*;

const PAGE: &str = "https://www.site.example/post/1";

fn capture() -> PageCapture {
    let mut capture = PageCapture::default();
    capture.opened(PAGE);
    capture
}

fn parser() -> PageParser {
    serde_json::from_value(json!({
        "id": "p1", "name": "A site", "pattern": "site\\.example", "later": 1,
        "filesSelectors": [{"selector": ".gallery img", "method": "css"}],
        "person": [{"selector": ".by", "regex": "by (.+)", "replaces": [["a", "b"]], "newer": 2}],
        "fixedPeople": ["Ann"],
        "urlReplacements": [{"from": "small", "to": "full", "useRegex": false, "why": "x"}],
        "cleanText": [" (official)"],
    }))
    .unwrap()
}

fn section(form: &ParserForm, title: &str) -> FormSection {
    let mut sections = form.view().sections.into_iter();
    sections.find(|section| section.title == title).unwrap()
}

/// The page answers the form's script with `values`.
fn answered(form: &mut ParserForm, values: serde_json::Value) -> bool {
    let capture = capture();
    let ParserTry { number, .. } = form.try_script(&capture);
    let answer = json!({"url": PAGE, "title": "x", "values": {"p1": values}}).to_string();
    form.tried(&capture, number, Some(&answer))
}

#[test]
fn a_parser_opened_is_saved_as_it_was() {
    let mut form = ParserForm::new(parser());
    let view = form.view();
    assert_eq!(view.title, "Page Parser “A site”");
    assert!(!view.changed);
    // The rows left empty say nothing.
    form.add(FormList::Links);
    form.add(FormList::LeftOut);
    form.add(FormList::Selectors {
        field: ParserField::Tags,
    });
    form.add(FormList::Fixed {
        field: ParserField::Series,
    });
    assert!(!form.changed());
    // What the form doesn't show is kept: "later", "newer", "why" and the CSS method.
    assert_eq!(form.save(), Some(parser()));
    assert!(form.saved());
}

#[test]
fn each_row_is_written_by_its_key() {
    let mut form = ParserForm::new(parser());
    let key = form.add(FormList::Selectors {
        field: ParserField::Tags,
    });
    form.set_text(key, RowText::Main, " .tag ");
    form.set_text(key, RowText::Property, "title");
    form.set_text(key, RowText::Regex, "#(\\w+) ");
    form.set_option(key, RowOption::XPath, true);
    form.set_option(key, RowOption::FirstWord, true);
    let change = form.add(FormList::Changes { selector: key });
    form.set_text(change, RowText::Main, "x");
    form.set_text(change, RowText::To, "y");
    let link = section(&form, "Link Changes").changes[0].key;
    form.set_option(link, RowOption::Regex, true);
    let name = section(&form, "People").lines[0].key;
    form.set_text(name, RowText::Main, "Tom");
    form.set_name("");
    assert!(form.changed());

    let saved = form.save().unwrap();
    assert_eq!(saved.name, None);
    assert_eq!(saved.fixed_people, ["Tom"]);
    assert!(saved.url_replacements[0].use_regex);
    assert_eq!(
        saved.tags,
        [Selector {
            selector: ".tag".into(),
            method: Some("xpath".into()),
            property: Some("title".into()),
            regex: Some("#(\\w+) ".into()),
            before_space_only: Some(true),
            replaces: Some(vec![("x".into(), "y".into())]),
            ..Default::default()
        }]
    );

    let gone = section(&form, "People").selectors[0].key;
    form.remove(gone);
    form.remove(link);
    form.remove(change);
    assert!(section(&form, "People").selectors.is_empty());
    assert!(section(&form, "Link Changes").changes.is_empty());
    assert!(section(&form, "Tags").selectors[0].changes.is_empty());
}

#[test]
fn only_one_selector_of_a_single_field_is_offered() {
    let mut form = ParserForm::new(parser());
    let labels = |form: &ParserForm, title| -> Vec<String> {
        let adds = section(form, title).adds.into_iter();
        adds.map(|add| add.label).collect()
    };
    assert_eq!(labels(&form, "Season"), ["Selector"]);
    assert_eq!(labels(&form, "People"), ["Selector", "Fixed Name"]);
    form.add(FormList::Selectors {
        field: ParserField::Season,
    });
    assert!(labels(&form, "Season").is_empty());
    // Neither text option for links.
    assert_eq!(section(&form, "Albums").selectors[0].options.len(), 1);
    assert_eq!(section(&form, "Season").selectors[0].options.len(), 3);
}

#[test]
fn what_each_selector_finds_is_told_under_it() {
    let mut form = ParserForm::new(parser());
    assert_eq!(form.view().reads, None);
    let people = FormList::Selectors {
        field: ParserField::Person,
    };
    let second = form.add(people);
    form.set_text(second, RowText::Main, "h1 >");
    let third = form.add(people);
    form.set_text(third, RowText::Main, "h1");
    let values = json!({"files": [["1.jpg", "2.jpg"]], "person": [["by Zoe"], null, []]});
    assert!(answered(&mut form, values.clone()));
    assert!(!answered(&mut form, values), "the same");
    let reads = form.view().reads;
    assert_eq!(reads.as_deref(), Some("It reads the open page."));
    let told = |form: &ParserForm, title| -> Vec<(String, bool)> {
        (section(form, title).selectors.into_iter())
            .map(|row| row.found.map(|found| (found.text, found.fault)).unwrap())
            .collect()
    };
    let files = "2 found: https://www.site.example/post/1.jpg, https://www.site.example/post/2.jpg";
    assert_eq!(told(&form, "Albums"), [(files.to_owned(), false)]);
    let zoe = ("Zoe".to_owned(), false);
    let nothing = ("Finds nothing here.".to_owned(), false);
    let unread = ("The page can’t read this selector.".to_owned(), true);
    assert_eq!(
        told(&form, "People"),
        [zoe.clone(), unread, nothing.clone()]
    );
    // The others keep theirs.
    form.remove(second);
    assert_eq!(told(&form, "People"), [zoe, nothing.clone()]);

    // An answer about the form as it was says nothing.
    let capture = capture();
    let before = form.try_script(&capture).number;
    form.set_text(third, RowText::Main, "h2");
    assert!(!form.tried(&capture, before, None));
    assert_eq!(told(&form, "People")[1], nothing);
    // The page doesn't answer.
    let last = form.try_script(&capture).number;
    assert!(form.tried(&capture, last, None));
    assert_eq!(form.view().reads, None);
}

#[test]
fn an_answer_to_an_older_try_is_not_the_last_one_s() {
    let mut form = ParserForm::new(parser());
    let capture = capture();
    let answer = |name: &str| {
        let values = json!({"p1": {"person": [[name]]}});
        json!({"url": PAGE, "title": "x", "values": values}).to_string()
    };
    let key = section(&form, "People").selectors[0].key;
    let first = form.try_script(&capture).number;
    form.set_text(key, RowText::Main, "h1");
    let second = form.try_script(&capture).number;
    assert!(!form.tried(&capture, first, Some(&answer("by Old"))));
    assert!(form.tried(&capture, second, Some(&answer("by New"))));
    let found = section(&form, "People").selectors[0].found.clone();
    assert_eq!(found.unwrap().text, "New");
}

#[test]
fn a_page_left_takes_what_was_found_with_it() {
    let mut form = ParserForm::new(parser());
    let capture = capture();
    let values = json!({"p1": {"person": [["by Ann"]]}});
    let answer = json!({"url": PAGE, "title": "x", "values": values}).to_string();
    let number = form.try_script(&capture).number;
    assert!(form.tried(&capture, number, Some(&answer)));
    assert!(form.view().reads.is_some());

    let number = form.try_script(&capture).number;
    assert!(form.left());
    assert_eq!(form.view().reads, None);
    assert!(section(&form, "People").selectors[0].found.is_none());
    assert!(
        !form.tried(&capture, number, Some(&answer)),
        "the last page's"
    );
    assert_eq!(form.view().reads, None);
    assert!(!form.left());
}

#[test]
fn a_form_says_why_it_is_not_saved() {
    let mut form = ParserForm::new(PageParser::default());
    assert_eq!(form.view().title, "Page Parser");
    assert_eq!(form.save(), None);
    let why = "Say which addresses it reads.";
    assert_eq!(form.view().error.as_deref(), Some(why));
    form.set_pattern("(");
    assert_eq!(form.view().error, None);
    assert_eq!(form.save(), None);
    assert!(form.view().error.unwrap().contains("isn’t a regular"));

    form.set_pattern(" site ");
    assert_eq!(form.save().unwrap().pattern, "site");
    assert!(form.view().saving);
    assert_eq!(form.save(), None, "once at a time");
    form.failed("No network.".into());
    assert_eq!(form.view().error.as_deref(), Some("No network."));

    // What is written while it is saved is left to save.
    form.save().unwrap();
    form.set_name("A site");
    assert!(!form.saved());
    assert!(form.view().changed && !form.view().saving);
    form.save().unwrap();
    assert!(form.saved());
}
