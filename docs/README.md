# orf documentation

Back to the [project README](../README.md).

## Usage

- [Desktop and browser](usage/desktop-and-web.md): the Nicotine+-style app, the WebAssembly build, and how each connects to an engine.
- [Daemon and slskd replacement](usage/daemon.md): `orfd`, its APIs, slskd compatibility, auth, integrations and Docker.
- [Streaming](usage/streaming.md): playing Soulseek files in aulos, rmpd and Subsonic apps.
- [Automation](usage/automation.md): from a wanted list to a tagged, scanned library.
- [Scripts](usage/scripts.md): Rhai scripts that react to events, in a sandbox.

## Configuration

- [Settings and migration](configuration/settings-and-migration.md): `orf.toml`, environment variables, secrets, and importing from Nicotine+ and slskd.

## Development

- [Architecture](development/architecture.md): decisions, crates, engine and workspace conventions.
- [soulseek-rs fork](development/soulseek-rs-fork.md): the patches orf needs in the protocol library.
- [Changes in other repos](development/ecosystem.md): playcore, tagcore, rmpd, aulos, opensubsonic-rs, packaging.
- [Roadmap](development/roadmap.md): parity matrix, milestones, testing and risks.
- [Design system](../design/system/orf/DESIGN.md): colours, type, components and gpui implementation notes.
