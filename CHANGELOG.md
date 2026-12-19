# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.1](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.3.0...v0.3.1) - 2026-12-19

### Miscellaneous

- *(deps)* onboard Renovate ([#45](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/45))
- configure Renovate ([#38](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/38))
- *(deps)* update esp-idf-svc requirement from 0.52 to 0.53 ([#35](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/35))
- *(deps)* bump dorny/paths-filter from 4.0.2 to 4.0.3 in the minor-and-patch group ([#34](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/34))
- *(deps)* bump mozilla-actions/sccache-action from 0.0.10 to 0.0.11 in the minor-and-patch group ([#33](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/33))

### Testing

- satisfy clippy assert_is_empty on Rust 1.99 ([#39](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/39))

### Ci

- heavy tier and release gate ([#47](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/47))
- move CI onto the shared ci-workflows blocks ([#46](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/46))
- stop branch-push runs and remove the unused changes job ([#44](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/44))
- run CodeQL weekly only ([#43](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/43))
- run CI in the merge queue
- move the CLA check to CLA Assistant ([#41](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/41))

## [0.3.0](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.2.4...v0.3.0) - 2026-07-17

### Features

- relicense to MPL-2.0 and require CLA ([#29](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/29))

## [0.2.4](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.2.3...v0.2.4) - 2026-07-17

### Miscellaneous

- complete crates.io metadata (documentation/homepage) ([#28](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/28))
- exclude shell and tooling scaffolding from language stats
- *(deps)* bump dorny/paths-filter from 4.0.1 to 4.0.2 in the minor-and-patch group ([#25](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/25))
- *(deps)* bump actions/checkout from 6.0.2 to 6.0.3 in the minor-and-patch group ([#23](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/23))
- *(deps)* bump the minor-and-patch group with 2 updates ([#22](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/22))

### Ci

- bump shared release workflow to App-token version ([#26](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/26))

## [0.2.3](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.2.2...v0.2.3) - 2026-04-05

### Bug Fixes

- clippy complex type warning in protocol.rs ([#19](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/19))
- *(ci)* add CI OK gate job ([#15](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/15))

### Miscellaneous

- enable clippy pedantic+nursery+cargo and fix all warnings ([#20](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/20))
- pin GitHub Actions to commit SHAs
- pin GitHub Actions to commit SHAs
- pin GitHub Actions to commit SHAs
- add CODEOWNERS for CI security
- add pre-commit config with Rust hooks ([#13](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/13))

### Performance

- *(ci)* use nextest and clippy --all-targets ([#17](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/17))
- *(ci)* replace rust-cache with sccache ([#16](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/16))

## [0.2.2](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.2.1...v0.2.2) - 2026-03-30

### Bug Fixes

- *(ci)* remove semver-check job for ESP-IDF embedded crate
- *(ci)* restore dependabot config with grouping

### Miscellaneous

- *(deps)* bump dorny/paths-filter from 3 to 4 ([#11](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/11))

### Ci

- add minor+patch grouping to dependabot

## [0.2.1](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.2.0...v0.2.1) - 2026-03-29

### Refactoring

- use thiserror derive for ParseError ([#7](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/7))

## [0.2.0](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.1.1...v0.2.0) - 2026-03-29

### Features

- *(ci)* add release environment to publish job
- *(ci)* trusted publishing + publish_no_verify

### Miscellaneous

- add .gitattributes for linguist-generated patterns
- align CI with org standards, add GitHub templates, update README
- align CI — reusable release, dependabot labels ([#4](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/4))

### Refactoring

- *(ci)* use shared reusable release workflow

### Ci

- skip semver-check when no Rust code changes
- auto-merge minor dependency updates

## [0.1.1](https://github.com/nightwatch-astro/esp-idf-improv-wifi/compare/v0.1.0...v0.1.1) - 2026-03-28

### Miscellaneous

- switch to Apache-2.0 license, update README ([#2](https://github.com/nightwatch-astro/esp-idf-improv-wifi/pull/2))
