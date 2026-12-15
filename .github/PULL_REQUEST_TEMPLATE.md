## 变更说明

<!-- 简述本次改动的目的与用户可见变化，如有关联 Issue 请补充 Closes #xxx -->

## 验证检查

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `cargo test --workspace --locked`
- [ ] 如涉及桌面端：`npm run --prefix desktop verify`
- [ ] 如涉及官网：`npm run --prefix site build`
- [ ] 确认未提交任何凭据、私钥或未脱敏诊断文件
- [ ] 如涉及 CLI 或用户行为变化，已同步更新文档
