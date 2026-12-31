# Vendored code

`tinyasr/` is an unmodified copy of `src`, `include`, `Cargo.toml` and `LICENSE` from
https://github.com/dkaraush/tinyasr at commit `c2e03f26442ab2e4b9e14c3919a85eede2f86d84` (Apache License 2.0).

It is copied for two reasons:

- The crate on crates.io (0.1.0) was published under GPL-3.0, before the project moved to Apache 2.0.
- A git dependency would clone every model file along with the code.
