# ISG 虚拟设备

在 Linux 上用两个终端运行下面的命令。第一个进程持有合成 GPU、HID 电源、设备时钟和操作记录。守护进程可通过 `--sim --sim-socket /tmp/isg-test/device.sock` 连接。设备和守护进程各自使用独立状态目录。

```sh
isg-sim serve --socket /tmp/isg-test/device.sock --state-dir /tmp/isg-test/equipment --driver 570
```

服务会以 `0700` 创建缺少的目录，以 `0600` 创建套接字、快照和锁。使用现有目录时，设备与套接字所在目录须由当前有效 UID 拥有，且只有所有者可写。各级祖先须由 root 或当前有效 UID 拥有，允许通过带粘滞位的 `/tmp` 进入受信目录。路径中的符号链接、多个硬链接的设备文件、组或其他人可写的快照及锁都会使操作失败。独立观察者与守护进程须以服务的有效 UID 连接。客户端在发出请求前核对内核提供的对端 UID，运行在 `isgd_t` 时还会核对服务域 `isg_sim_t`。

```sh
isg-sim inspect --socket /tmp/isg-test/device.sock
isg-sim program --socket /tmp/isg-test/device.sock --event '{"event":"at","at_ms":100}'
isg-sim program --socket /tmp/isg-test/device.sock --event '{"event":"hid_capture","connector":"c0","currents_ma":[6100,6200,6300,6400,6500,6600],"alarm":true}'
isg-sim program --socket /tmp/isg-test/device.sock --event '{"device":"gpu-a","device_epoch":1,"operation":"set_power_limit","nth":1,"effect":"commit_drop_ack"}'
```

当前画像为 `modern-pair`。初次建库可选驱动 535、570、590、620。再次打开目录会载入既有初态和此后接受的事件。旧式全域时钟偏移的 `pstate` 是 4294967295。每条控制请求均携带 BDF 并核对会话所持的 UUID 和设备代次。模拟时钟从 0 纳秒开始。推进时钟会消费到期回包，采集时间由设备采集事件独立更新。

`program` 的 `--device` 默认为 `0000:21:00.0`。通过 `{"event":"inject","fault":...}` 可送入 `isg-protocol::SimFault`。设备专用事件由 `Program` 定义。带代次和采集序号的 HID 报告可分别验证短报告、错误身份、重复样本和迟到回包。

```json
{"event":"hid_report","serial":"SIM-PSU-A","provider_epoch":1,"connector":"c0","seq":1,"collected_at_ms":100,"report":{"stream":"currents","pins_ma":[6100,6200,6300,6400,6500,6600]}}
```

`inspect` 输出 JSON。按 `devices[].id` 查找卡，可观察 `power_limit_mw`、`fans[].mode` 及 `settings`。`writes` 是从同一顺序操作记录生成的写入视图，携带内核对端 PID、角色、事务号、请求值、下层返回和后续实际回读。`called` 表示已进入解析成功的设备入口，`accepted` 表示设备采纳，`changed` 表示设备状态发生变化。丢回执可以和已采纳同时出现。设备提供者和观察者使用独立连接。

普通设备调用最多接收 1 MiB 的序列化响应，整次交换限时 15 秒。`inspect` 可接收 128 MiB，限时 120 秒，供测试读取较长的设备日志。每片须有有效内容。接收端同时限制分片的数量和实际传输字节，超限或超时会关闭该连接并报告具体原因。

`isg-sim scanner --input FILE` 接受三种脚本。库模型的 `input` 使用第 14 章四锚点用例的数据，外层为 `{"mode":"library_model","device":"gpu-a","input":...}`。驱动回放接受具名事件，压力模型接受每轮布尔结果。

```json
{"mode":"driver_blackbox","events":[{"event":"start","accepted":true},{"event":"callback","registered":false},{"event":"progress","percent":44},{"event":"cancel","accepted":true},{"event":"complete","status":"cancelled","summary":{}}]}
```

```json
{"mode":"stress","rounds":[true,true,true,true,true,true,true,true,true,false]}
```

`cargo test -p isg-sim` 从[公开场景](../../docs/discovery/deep/14-virtual-hardware-simulator-spec.md)读取总线与 Scanner 的冻结输入和期望。Linux 进程测试额外检查设备所有者在客户端收到 SIGKILL 后仍保留手动风扇、功率设置和实际请求归属。涉及 isgd 与 systemd 的恢复验收使用工作区集成夹具。

