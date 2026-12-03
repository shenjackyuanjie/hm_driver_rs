# hm_driver_rs

[中文](README.md) | [English](README.en.md)

A native Rust UI automation library built on HDC, the official HarmonyOS UITest Agent, and Hypium JSON RPC. It provides an asynchronous API and a blocking facade enabled by default.

- Device and application management, file transfer, screenshots, and screen operations;
- Selectors, UI trees, XPath, UI control interactions, windows, and event listeners;
- Multi-touch, knuckle, mouse, stylus, trackpad, and crown input;
- Clipboard, dark/light mode, time/time zone, fonts, and network simulation;
- Focus input, key modes, display density/sleep/lock screen, managed network sessions, and device logs.

Current crate version: `1.2.0`. Hypium alignment version: `26.0.1.105`, available via
`hm_driver_rs::HYPIUM_ALIGNMENT_VERSION`.
See the [Hypium alignment record](docs/hypium-alignment.md) for implemented and pending features.

## 1.2.0 Capabilities and Limitations

- `InputTextMode` and current-focus input require API Level 20 or later; key long presses and double clicks use the device-side `uinput`.
- After `DeviceLogger` calls `start_log()`, call `stop_log()` to complete log retrieval and cleanup. `close()` also stops the logging task, but releasing only the last handle is not a substitute for complete cleanup.
- Managed network interfaces and explicit scenario APIs should not be mixed; existence queries rely on device-side `bm` / `ls` output.
- ARM64 Agent `v1.2.5` is marked `official_reference_only`; capabilities added in this release have not yet been verified on a physical device.

For concrete examples, see [Capabilities and Usage](docs/capabilities.md) and the [Integration and Session Guide](docs/usage.md).

## Quick Start

Prepare Rust **1.88+** and an authorized, online HarmonyOS device. Confirm that HDC can discover the device:

```text
hdc list targets -v
```

Add the dependency:

```toml
[dependencies]
hm_driver_rs = "1.2.0"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

`blocking` (synchronous API) and `embedded-agents` (embedded official Agent) are enabled by default.
HDC can be configured through the builder, the `HDC_PATH` environment variable, or `PATH`.

```rust,no_run
use hm_driver_rs::{AgentSource, DeviceSelector, HmDriver, Result, Selector};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<()> {
    let driver = HmDriver::builder()
        .device(DeviceSelector::Auto)
        .agent_source(AgentSource::Embedded)
        .connect()
        .await?;

    let button = driver
        .wait_for(
            &Selector::new().text("确定").clickable(true),
            Duration::from_secs(3),
        )
        .await?;
    button.click().await?;

    driver.close().await
}
```

`DeviceSelector::Auto` succeeds only when exactly one device is online. When connecting multiple devices, explicitly use
`DeviceSelector::Serial(DeviceSerial::new(...))`.

## Documentation

| Document | Contents |
| --- | --- |
| [Changelog](CHANGELOG.md) | Unreleased changes, historical releases, and upgrade requirements |
| [Integration and Session Guide](docs/usage.md) | Dependencies and features, blocking API, device/HDC configuration, waiting, recovery and cleanup, raw calls, and privacy |
| [Capabilities and Usage](docs/capabilities.md) | Input gestures, system utilities, applications/files, Selectors, UI trees, XPath, events, and windows |
| [Runnable Examples](docs/usage.md#可运行示例) | Connection, Selector/UI tree, blocking facade, input/gestures, and offline examples |
| [Agent Compatibility and Sources](docs/agents.md) | Architecture/version selection, transport, embedded cache, and external directories |
| [Testing Guide](docs/testing.md) | Unit tests, feature checks, and on-device smoke tests |
| [Hypium Alignment Record](docs/hypium-alignment.md) | Implemented features, itemized pending features, and verification records (also included in the crate documentation) |
| [API Documentation](https://docs.rs/hm_driver_rs) | Types, methods, and parameter descriptions |

## Acknowledgments and License

Thanks to [hmdriver2](https://github.com/codematrixer/hmdriver2) for API and wire-protocol references,
and to Huawei's [DevEco Testing Hypium](https://developer.huawei.com/consumer/cn/doc/harmonyos-guides/hypium-python-guidelines)
for the official Agent and overall solution.

This crate is licensed under [Apache-2.0](LICENSE). For Agent sources and third-party license records, see
the [Agent Asset Documentation](assets/README.md) and [Third-Party Notices](THIRD_PARTY_NOTICES.md).
