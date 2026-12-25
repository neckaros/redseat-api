//! Undo and redo.

use super::PhotoDoc;

/// How many edits can be undone.
const MOST: usize = 200;

/// A photo being edited, with the edits to undo and redo.
#[derive(Debug, Clone)]
pub struct Editor {
    doc: PhotoDoc,
    undo: Vec<PhotoDoc>,
    redo: Vec<PhotoDoc>,
    gesture: Option<Gesture>,
}

/// The gesture going on: its edits are undone as one.
#[derive(Debug, Clone)]
struct Gesture {
    name: String,
    /// The document as it started, until an edit changes it.
    start: Option<PhotoDoc>,
}

impl Editor {
    pub fn new(doc: PhotoDoc) -> Self {
        Editor {
            doc,
            undo: Vec::new(),
            redo: Vec::new(),
            gesture: None,
        }
    }

    pub fn doc(&self) -> &PhotoDoc {
        &self.doc
    }

    /// One edit.
    pub fn edit<R>(&mut self, change: impl FnOnce(&mut PhotoDoc) -> R) -> R {
        self.settle();
        let result = self.drag("", change);
        self.settle();
        result
    }

    /// One of the many edits of `gesture` (a slider or a handle being dragged, a text
    /// being typed): they are undone as one, until another gesture, another edit or
    /// [`Self::settle`].
    pub fn drag<R>(&mut self, gesture: &str, change: impl FnOnce(&mut PhotoDoc) -> R) -> R {
        if self.gesture.as_ref().is_none_or(|had| had.name != gesture) {
            self.settle();
            self.gesture = Some(Gesture {
                name: gesture.to_owned(),
                start: Some(self.doc.clone()),
            });
        }
        let result = change(&mut self.doc);
        let doc = &self.doc;
        let start = (self.gesture.as_mut())
            .and_then(|gesture| gesture.start.take_if(|start| *start != *doc));
        if let Some(start) = start {
            self.undo.push(start);
            if self.undo.len() > MOST {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        result
    }

    /// The gesture is over: the next one is undone on its own.
    pub fn settle(&mut self) {
        // One that came back to where it started is nothing to undo.
        let edited = self.gesture.take().is_some_and(|had| had.start.is_none());
        if edited && self.undo.last() == Some(&self.doc) {
            self.undo.pop();
        }
    }

    /// The gesture is given up: the document is as it started.
    pub fn cancel(&mut self) {
        let edited = self.gesture.take().is_some_and(|had| had.start.is_none());
        if edited && let Some(start) = self.undo.pop() {
            self.doc = start;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.settle();
        if let Some(doc) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.doc, doc));
        }
    }

    pub fn redo(&mut self) {
        self.settle();
        if let Some(doc) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.doc, doc));
        }
    }
}
