# Contributing to Print Panel

Contributions can be written in English or Spanish. For a visual change, include a screenshot with sample data. For a printer integration, include the firmware you tested and which features you could verify.

## Run locally

On Ubuntu 26.04, install the development libraries and Rust 1.95 or newer.

```sh
sudo apt update
sudo apt install libgtk-3-dev libssl-dev libcurl4-openssl-dev libayatana-appindicator3-1 libsecret-1-0 librsvg2-common dpkg-dev
cargo test --locked
cargo run --locked -- --demo
```

Build the `.deb` with `./packaging/build-deb.sh`. Export the full SVG catalogue with `cargo run --locked -- --export-models dist/vectors`.

## Add a printer model

1. Add an entry to [`assets/models.json`](assets/models.json) with a stable key, full name, short label, silhouette key and supported connectors. Include it in the `order` list. For a model that OrcaSlicer reports, add its verified code to `bambu_codes` when applicable.
2. Reuse an existing silhouette for a shared chassis, or add original SVG geometry under `drawings` with a standard and bold variant. Check the model preview and render the status icon at small sizes.
3. Update the [model gallery](docs/models.md) and run the tests. In the pull request, state whether you verified the drawing, the connection or both.

## Add a connector

Implement the read-only status transport in [`src/transport.rs`](src/transport.rs) and translate its telemetry into the [`Snapshot`](src/core.rs) fields used by the panel. Include tests for the status transitions, disconnects, malformed responses and authentication errors that the connector can report. Document the local endpoint and authentication method, then list the features verified on real hardware or with fixtures.

Use sample IP addresses and serial numbers in fixtures, logs and screenshots. Remove access codes, API keys, job names and camera footage before sharing a reproduction.

## Submit the change

Fork the repository, push a topic branch and open a pull request against `main`. Include the problem, the test result and any compatibility limits. **CI and release** runs the tests, builds and installs the package, and provides a pull-request artifact for review. Maintainers publish a release by pushing a tag that matches the package version, such as `v0.3.0`.
