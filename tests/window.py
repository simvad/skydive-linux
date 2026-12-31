"""The window the desktop tests act on. Writes what happens to it to the file it is given, a line each."""
import sys

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

GLib.set_prgname("skydive-fixture")
log = open(sys.argv[1], "a", buffering=1)


def say(*what):
    print(*what, file=log)


window = Gtk.Window(title="Skydive Fixture")
window.set_default_size(600, 400)
column = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
area = Gtk.EventBox()
area.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON_RELEASE_MASK | Gdk.EventMask.SCROLL_MASK | Gdk.EventMask.SMOOTH_SCROLL_MASK | Gdk.EventMask.BUTTON_MOTION_MASK)
area.set_size_request(-1, 200)
kinds = {Gdk.EventType.BUTTON_PRESS: "press", Gdk.EventType._2BUTTON_PRESS: "double"}
area.connect("button-press-event", lambda _, e: say(kinds.get(e.type, "other"), e.button))
area.connect("button-release-event", lambda _, e: say("release", e.button, int(e.x)))
area.connect("scroll-event", lambda _, e: say("scroll", e.direction.value_nick))
entry = Gtk.Entry()
entry.connect("changed", lambda e: say("text", e.get_text()))
entry.connect("activate", lambda e: say("enter"))
button = Gtk.Button(label="Try it")
button.connect("clicked", lambda _: say("clicked"))
column.pack_start(area, True, True, 0)
column.pack_start(entry, False, False, 0)
column.pack_start(button, False, False, 0)
if "secret" in sys.argv:
    # One that is shown to the person, as after "show the password", and one that is not.
    for name, shown in (("Password", True), ("Code", False)):
        field = Gtk.Entry(text="hunter2", visibility=shown)
        field.get_accessible().set_name(name)
        column.pack_start(field, False, False, 0)
        entry = field if shown else entry
window.add(column)
window.connect("window-state-event", lambda _, e: say("state", int(e.new_window_state)))
window.connect("destroy", lambda _: (say("closed"), Gtk.main_quit()))
window.show_all()
window.connect("map-event", lambda *_: GLib.timeout_add(400, lambda: say("ready")))
entry.grab_focus()
Gtk.main()
