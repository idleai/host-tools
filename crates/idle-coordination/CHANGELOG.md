# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.8.0](https://github.com/idleai/host-tools/compare/idle-coordination-v0.7.5...idle-coordination-v0.8.0) - 2027-01-02

### Other

- Scope workspace windows to verified logins and persist host-approved links and dispatch records
- Bind member calls to the verified provider and audit workspace decisions
- Verify checkout lifetimes and support federated recipients, role edits and durable settings retries
- Bind local authority calls, late replies and retry receipts to a verified checkout
- Apply workspace membership and invitation revisions through the authority
- Persist conditional member settings separately from authored files

## [0.7.3](https://github.com/idleai/host-tools/compare/idle-coordination-v0.7.2...idle-coordination-v0.7.3) - 2026-12-28

### Other

- update Cargo.lock dependencies

## [0.7.1](https://github.com/idleai/host-tools/compare/idle-coordination-v0.7.0...idle-coordination-v0.7.1) - 2026-12-28

### Other

- update Cargo.lock dependencies

## [0.7.0](https://github.com/idleai/host-tools/compare/idle-coordination-v0.6.3...idle-coordination-v0.7.0) - 2026-11-02

### Added

- persist shared session inputs and restore imported task groups ([#42](https://github.com/idleai/host-tools/pull/42))

## [0.6.3](https://github.com/idleai/host-tools/compare/idle-coordination-v0.6.2...idle-coordination-v0.6.3) - 2026-11-01

### Other

- adopt internal releases within the selected major ([#40](https://github.com/idleai/host-tools/pull/40))

## [0.5.4](https://github.com/idleai/host-tools/compare/idle-coordination-v0.5.3...idle-coordination-v0.5.4) - 2026-10-28

### Other

- update Cargo.lock dependencies

## [0.5.3](https://github.com/idleai/host-tools/compare/idle-coordination-v0.5.2...idle-coordination-v0.5.3) - 2026-10-26

### Fixed

- release coordination owner locks on shutdown ([#35](https://github.com/idleai/host-tools/pull/35))

## [0.5.2](https://github.com/idleai/host-tools/compare/idle-coordination-v0.5.1...idle-coordination-v0.5.2) - 2026-10-25

### Fixed

- *(coordination)* leave room for peer replies between inventory polls

### Other

- Finish both peer inventory directions before polling again
- Keep peer deadlines independent of inventory polling

## [0.5.1](https://github.com/idleai/host-tools/compare/idle-coordination-v0.5.0...idle-coordination-v0.5.1) - 2026-10-25

### Other

- update Cargo.lock dependencies

## [0.5.0](https://github.com/idleai/host-tools/compare/idle-coordination-v0.4.0...idle-coordination-v0.5.0) - 2026-10-23

### Other

- Carry runner calls and approvals over native runtime connections ([#25](https://github.com/idleai/host-tools/pull/25))
- Authorize daemon runner sessions through native workspace grants ([#24](https://github.com/idleai/host-tools/pull/24))

## [0.4.0](https://github.com/idleai/host-tools/compare/idle-coordination-v0.3.1...idle-coordination-v0.4.0) - 2026-10-11

### Other

- Transfer workspace coordination to a daemon-owned helper ([#23](https://github.com/idleai/host-tools/pull/23))

## [0.3.1](https://github.com/idleai/host-tools/compare/idle-coordination-v0.3.0...idle-coordination-v0.3.1) - 2026-10-09

### Added

- connect native clients to Codex workspace relays ([#22](https://github.com/idleai/host-tools/pull/22))

## [0.3.0](https://github.com/idleai/host-tools/compare/idle-coordination-v0.2.0...idle-coordination-v0.3.0) - 2026-10-08

### Other

- *(f43/activity-editor)* serve indexed Activity timelines and exact previews ([#21](https://github.com/idleai/host-tools/pull/21))

## [0.2.0](https://github.com/idleai/host-tools/compare/idle-coordination-v0.1.5...idle-coordination-v0.2.0) - 2026-10-08

### Other

- *(f43/d10-workspace-config)* persist repository workspace definitions ([#20](https://github.com/idleai/host-tools/pull/20))

## [0.1.5](https://github.com/idleai/host-tools/compare/idle-coordination-v0.1.4...idle-coordination-v0.1.5) - 2026-10-07

### Other

- update Cargo.lock dependencies

## [0.1.4](https://github.com/idleai/host-tools/compare/idle-coordination-v0.1.3...idle-coordination-v0.1.4) - 2026-10-05

### Fixed

- restore Windows releases and publish one combined host bundle ([#18](https://github.com/idleai/host-tools/pull/18))

## [0.1.3](https://github.com/idleai/host-tools/compare/idle-coordination-v0.1.2...idle-coordination-v0.1.3) - 2026-10-05

### Other

- *(f43-d9)* resolve latest compatible releases at build start ([#17](https://github.com/idleai/host-tools/pull/17))

## [0.1.2](https://github.com/idleai/host-tools/compare/idle-coordination-v0.1.1...idle-coordination-v0.1.2) - 2026-10-05

### Other

- *(f43-d8)* automate releases and compatible dependency adoption ([#15](https://github.com/idleai/host-tools/pull/15))

## [0.1.1](https://github.com/idleai/host-tools/compare/idle-coordination-v0.1.0...idle-coordination-v0.1.1) - 2026-10-05

### Other

- *(deps)* bump sha2 from 0.10.9 to 0.11.0 ([#9](https://github.com/idleai/host-tools/pull/9))
- *(deps)* bump base64 from 0.22.1 to 0.23.1 ([#10](https://github.com/idleai/host-tools/pull/10))
- *(f43-d7)* multiplex native services in one host ([#12](https://github.com/idleai/host-tools/pull/12))
- *(f43/d6)* retire legacy clients and publish host packages ([#6](https://github.com/idleai/host-tools/pull/6))
