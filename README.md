# Instrumentum-Superfrequentationis-Graphicae

ISG 是 Linux 无头 GPU 控制与遥测工具。`isgd` 通过 Unix 套接字向 `isgctl` 提供能力查询、频偏、功率、风扇、配置试用及供电保护。可用设置取决于设备和驱动暴露的接口。独立的 `isg-sim` 支持无卡开发，并允许在守护进程退出后观察虚拟设备。

## 构建与运行

```sh
cargo build --locked --workspace
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
```

要运行虚拟设备，在同一 Linux 用户下执行以下命令。每个用例可以使用自己的临时目录。

```sh
run=$(mktemp -d)
./target/debug/isg-sim serve --socket "$run/device.sock" --state-dir "$run/hardware" --driver 570 &
sim_pid=$!
for _ in $(seq 1 100); do [ -S "$run/device.sock" ] && break; sleep 0.1; done
./target/debug/isgd --sim --sim-socket "$run/device.sock" --socket "$run/control.sock" --state-dir "$run/control" &
daemon_pid=$!
for _ in $(seq 1 100); do [ -S "$run/control.sock" ] && break; sleep 0.1; done
./target/debug/isgctl --socket "$run/control.sock" --json probe-caps
./target/debug/isgctl --socket "$run/control.sock" status
kill "$daemon_pid"
wait "$daemon_pid"
kill "$sim_pid"
wait "$sim_pid" || [ "$?" -eq 143 ]
```

[控制协议与架构](docs/SPEC.md) · [RPM、DEB 与离线验收](scripts/README.md) · [硬件验收](docs/HARDWARE-ACCEPTANCE.md) · [已核实的算法与黄金用例](docs/discovery/deep/13-golden-test-vectors.md) · [发行版与逐项支持条件](docs/discovery/deep/15-revised-linux-feasibility.md)

按 [MIT 许可证](LICENSE) 分发。
