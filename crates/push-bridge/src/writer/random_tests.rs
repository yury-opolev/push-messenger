//! Random turns against a chat whose server answers late, refuses edits and loses the connection:
//! every word is there once.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use super::*;
use crate::messenger::param;

/// What the server did not answer yet.
enum Open {
    Send(ClientMsgId),
    Edit {
        message: ClientMsgId,
        edit: ClientMsgId,
        before: String,
    },
}

#[derive(Default)]
struct Server {
    lines: RefCell<Vec<(ClientMsgId, String)>>,
    open: RefCell<VecDeque<Open>>,
    random: RefCell<usize>,
}

impl Server {
    fn below(&self, limit: usize) -> usize {
        let mut random = self.random.borrow_mut();
        *random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345) % 2_147_483_648;
        (*random >> 8) % limit
    }

    /// Another message comes.
    fn is_passed(&self) {
        let other = (ClientMsgId::new(), String::new());
        self.lines.borrow_mut().push(other);
    }

    /// The server answers the oldest request.
    fn answers(&self, writer: &mut Writer, may_refuse: bool) {
        let Some(open) = self.open.borrow_mut().pop_front() else {
            return;
        };
        match open {
            Open::Send(id) => writer.is_sent(id),
            Open::Edit {
                message,
                edit,
                before,
            } if may_refuse && self.below(4) == 0 => {
                let mut lines = self.lines.borrow_mut();
                let line = lines.iter_mut().find(|(id, _)| *id == message);
                line.expect("a message").1 = before;
                writer.is_refused(edit);
            }
            Open::Edit { message, .. } => writer.is_edited(message),
        }
    }
}

impl Outlet for Server {
    fn place(&self, id: ClientMsgId) -> Place {
        match self.lines.borrow().last() {
            Some(line) if line.0 == id => Place::Newest,
            _ if self.below(5) == 0 => Place::Unknown,
            _ => Place::Passed,
        }
    }

    fn send(&self, body: &str) -> Outcome {
        if self.below(12) == 0 {
            return Outcome::Later;
        }
        let (id, text) = (ClientMsgId::new(), param(body, "text").expect("a text"));
        self.lines.borrow_mut().push((id, text));
        self.open.borrow_mut().push_back(Open::Send(id));
        Outcome::Taken(id)
    }

    fn edit(&self, id: ClientMsgId, body: &str) -> Outcome {
        assert_eq!(self.place(id), Place::Newest);
        let edits = self.open.borrow();
        let is_edit = |open: &Open| matches!(open, Open::Edit { message, .. } if *message == id);
        assert!(!edits.iter().any(is_edit), "one edit of it at a time");
        drop(edits);
        match self.below(12) {
            0 => return Outcome::Later,
            1 => return Outcome::Never,
            _ => {}
        }
        let (edit, text) = (ClientMsgId::new(), param(body, "text").expect("a text"));
        let mut lines = self.lines.borrow_mut();
        let line = lines.last_mut().expect("a message");
        let before = std::mem::replace(&mut line.1, text);
        self.open.borrow_mut().push_back(Open::Edit {
            message: id,
            edit,
            before,
        });
        Outcome::Taken(edit)
    }
}

fn does_something(server: &Server, writer: &mut Writer, words: &mut usize, now: &mut Instant) {
    let last_call = |is_last_call| Moment {
        now: *now,
        is_connected: server.below(6) > 0,
        is_near_limit: server.below(6) == 0,
        is_last_call,
    };
    match server.below(12) {
        0..=3 => {
            for _ in 0..[1, 3, 300][server.below(3)] {
                writer.text(&format!("w{words} "), *now);
                *words += 1;
            }
        }
        4 => writer.end_text(),
        5 => server.is_passed(),
        6 => {
            writer.write(server, last_call(true));
            server.is_passed();
        }
        7 | 8 => server.answers(writer, true),
        9 => *now += Duration::from_millis(700),
        10 => writer.thinking("hm"),
        _ => writer.write(server, last_call(false)),
    }
}

#[test]
fn each_word_of_a_random_turn_is_in_the_chat_once() {
    for seed in 0..150 {
        let server = Server::default();
        *server.random.borrow_mut() = seed * 7_919 + 1;
        let mut writer = Writer::new(TextFormat::Plain);
        let (mut words, mut now) = (0, Instant::now());
        for _ in 0..60 {
            does_something(&server, &mut writer, &mut words, &mut now);
        }
        writer.finish(now);
        for _ in 0..200 {
            now += EDIT_INTERVAL;
            let calm = Moment {
                now,
                is_connected: true,
                is_near_limit: false,
                is_last_call: false,
            };
            writer.write(&server, calm);
            server.answers(&mut writer, false);
        }
        let mut read: BTreeMap<usize, usize> = (0..words).map(|word| (word, 0)).collect();
        for (_, line) in server.lines.borrow().iter() {
            let numbers = line
                .split_whitespace()
                .filter_map(|word| word.strip_prefix('w'));
            for number in numbers.filter_map(|number| number.parse().ok()) {
                *read.entry(number).or_default() += 1;
            }
        }
        read.retain(|_, count| *count != 1);
        assert!(read.is_empty(), "turn {seed}: {read:?}");
    }
}
