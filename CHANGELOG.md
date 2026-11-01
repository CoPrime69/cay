# Changelog

All notable changes to Cay are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Cay uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0.0, a minor
release may change behaviour when its entry says so.

## [Unreleased]

### Added

- Memory is sealed under keys kept outside the database; forgetting deletes the keys first, and a lost key starts a new memory and keeps the old file.
- Repository scaffold: workspace, crate skeletons, contributor files.
