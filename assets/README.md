# UITest Agent 资源

本目录中的五个动态库与官方
`devecotesting-hypium-26.0.1.105.zip` 软件包内的
`xdevice_devicetest-26.0.1.105-py3-none-any.whl` 逐字节一致，其 wheel 内原始目录为
`devicetest/res/prototype/native/`。

文件大小和 SHA-256 摘要固定记录在 [`agents.json`](agents.json)。2026-12-02 对本地
官方新包进行复核：`v1.1.3`、`v1.1.5`、`v1.1.12` 和 x86_64 `v1.1.12` 与
`26.0.0.500` 逐字节一致；ARM64 新分支 Agent 由 `v1.2.3` 更新为 `v1.2.5`，大小为
592053，SHA-256 为
`c721402548a90fd7e77b36ffec6127068e3a5ec887bafd7e91bed34c3bc1d2f6`。
`v1.2.5` 已在 ARM64 真机通过[冒烟测试](../docs/testing.md#真机验证范围)，compatibility 为 `locally_verified`。

用于复核的包摘要：

- ZIP SHA-256：`8a64ce9d59245ca17c8106b1cebfb44a3653b3a67209861447ad988b7442107f`
- XDevice DeviceTest wheel SHA-256：`90db477af0406f633d14961ea5db0490ebb0e2bc5f1198d09c54784d604706a1`

官方 ZIP、wheel 与 Python 源码仅供本地分析，不纳入 Git 或 Cargo 发布包。
仓库根目录中的下载包和 `.local-analysis/` 已加入 `.gitignore`。

本 crate 的 Cargo 元数据声明为 `license = "Apache-2.0"`、`publish = true`；
官方 Agent 是第三方二进制，该声明不替代其自身的许可条件。第三方记录见
[`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md)。

本项目将 MIT 许可的 `hmdriver2` 1.4.4 用作 API 和线协议参考，但没有复制其实现。
