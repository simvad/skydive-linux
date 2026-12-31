//! Reads and presses what is in a real window, through accessibility. Run only within a private Xvfb + dbus-run-session pair.
use gtk::prelude::*;
use serde_json::{json, Value};
use std::process::Command;

const TITLE: &str = "Skydive fixture";

/// What the program asks of its own short-lived helper about this window: all that is in it, or, with an element, to press that one.
fn inspect(press: Option<&Value>) -> Value {
    let mut helper = Command::new(env!("CARGO_BIN_EXE_skydive-linux"));
    helper.arg("--inspect-ui").arg(std::process::id().to_string()).arg(TITLE);
    if let Some(element) = press {
        // Where the window is, is not known here.
        helper.args(["", ""]).arg(element.to_string());
    }
    let out = helper.output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn named(seen: &Value, name: &str) -> Value {
    let all = seen["elements"].as_array().unwrap_or_else(|| panic!("nothing was seen: {seen}"));
    all.iter().find(|e| e["name"] == name).unwrap_or_else(|| panic!("no {name} in {seen}")).clone()
}

/// Whether the self-check says that password fields can be told.
fn is_accessible(bus: Option<&str>) -> Value {
    let mut check = Command::new(env!("CARGO_BIN_EXE_skydive-linux"));
    check.arg("--doctor");
    if let Some(bus) = bus {
        check.env("DBUS_SESSION_BUS_ADDRESS", bus);
    }
    serde_json::from_slice::<Value>(&check.output().unwrap().stdout).unwrap()["accessibility"].clone()
}

#[test]
#[ignore = "requires a private graphical session"]
fn accessible_actions() {
    assert_eq!(std::env::var("SKYDIVE_ISOLATED").as_deref(), Ok("1"));
    assert_eq!((is_accessible(None), is_accessible(Some("unix:path=/nowhere"))), (json!(true), json!(false)));
    gtk::init().unwrap();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(TITLE);
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let button = gtk::Button::with_label("Try it");
    let presses = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = presses.clone();
    button.connect_clicked(move |_| count.set(count.get() + 1));
    column.add(&button);
    for (name, hidden) in [("Subject", false), ("Entrance", true)] {
        let field = gtk::Entry::new();
        field.set_visibility(!hidden);
        gtk::atk::prelude::AtkObjectExt::set_name(&field.accessible().unwrap(), name);
        column.add(&field);
    }
    window.add(&column);
    window.show_all();

    let helper = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(600));
        let seen = inspect(None);
        // A hidden field is secret whatever it is called.
        assert_eq!((&named(&seen, "Subject")["secret"], &named(&seen, "Entrance")["secret"]), (&json!(false), &json!(true)));
        let there = named(&seen, "Try it");
        let mut gone = there.clone();
        gone["name"] = json!("Something else");
        assert_eq!(inspect(Some(&gone)), json!(false), "pressed what is not there");
        assert_eq!(inspect(Some(&there)), json!(true));
    });
    // Until the helper is done: the window has to answer it from here.
    let since = std::time::Instant::now();
    while !helper.is_finished() && since.elapsed().as_secs() < 20 {
        gtk::main_iteration_do(false);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(helper.is_finished(), "the helper did not answer");
    helper.join().unwrap();
    while gtk::events_pending() {
        gtk::main_iteration();
    }
    assert_eq!(presses.get(), 1);
}
