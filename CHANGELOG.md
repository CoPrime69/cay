# Changelog

All notable changes to Cay are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Cay uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0.0, a minor
release may change behaviour when its entry says so.

## [Unreleased]

### Added

- Cay remembers typed statements, people and projects, and outcome notes, asks before keeping what it learned or read or anything shaped like a code, refuses secrets, and finds them again for a request.
- Memory is sealed under keys kept outside the database; forgetting deletes the keys first, a lost key starts a new memory and keeps the old file, and a key that will not open right now changes nothing.
- Repository scaffold: workspace, crate skeletons, contributor files.
- The island: a plain window at the top of the screen with a tray icon, text input and question, confirm, progress, done and error views.
- Typed commands run end to end: "open notepad", "make a folder called X", display and audio switching, with the emergency stop hotkey. A display change goes back by itself after 15 seconds unless you keep it.
- Cay can read and use any app's screen: UI Automation on Windows, one action on one element at a time,
  read back after each. A message in any app goes to the chat the screen shows, only if that is who you
  named, only on "send it", and is checked in the chat afterwards.
- Composite skills run as their own gated steps, and a generic click takes its class from the element
  it acts on, so a "Send" button needs "send it", a "Pay" button is never clicked, and any other
  button or menu item waits for "yes" on every site.

### Changed

- The rules router leaves any double reading to the model instead of picking the pattern with more
  fixed words, and ignores carrier words such as "please" and "zara" around a command.
