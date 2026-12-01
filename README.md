# LeafKVM Controller

This repository contains components for LeafKVM:

* Server ([crates/leafkvm-server](./crates/leafkvm-server))
* GUI on device screen ([crates/leafkvm-gui](crates/leafkvm-gui))
* Web frontend ([ui](./ui))
* Communication protocol definition ([proto](./proto))

See [br-external](https://github.com/leafkvm/br-external) for the complete LeafKVM system image.

## License

- `crates/slint-drm/`: [GPL-3.0-only](crates/slint-drm/LICENSE)
- Other `crates/`: [AGPL-3.0-only](crates/LICENSE)
- `proto/` (Protobuf schemas): [0BSD](proto/LICENSE)
- `ui/`: [GPL-2.0-only](ui/LICENSE). Derived from the JetKVM project.

For new contributions outside `ui/`, the project requests permission to offer the contributed material under additional licenses, including commercial terms. See [Contributing to LeafKVM](CONTRIBUTING.md) for the agreement and how to accept it.
