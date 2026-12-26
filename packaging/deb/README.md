# Ubuntu DEB

在目标 Ubuntu amd64 发行版上，用已校验的五个发布二进制构建核心包和同版本桌面包。输出目录位于源码树外。

```sh
bash packaging/deb/build.sh /path/to/isg-release /path/to/debs
```

`isg` 安装命令行工具、模拟器和硬件控制服务。计算进程使用持久的本地系统账号 `isg-compute`。该账号需要锁定密码、使用禁止登录的 shell，并以同名组为主组。服务单元为运行中的计算进程添加 `render` 组。安装程序会核对已有账号的补充组，并在缺少 `render` 时创建它。卸载后保留账号和组，以便重装时沿用原 UID 和 GID。

首次安装后可手动启动 `isgd.service`。控制服务会拉起私有的 `isg-compute.socket`，有连接时才启动对应的 worker 实例。升级时，维护脚本按本机的 `policy-rc.d` 策略重启已经运行的控制服务和模拟器。维护脚本 `prerm` 仅在卸载或降级目标满足 `lt '0.4.0~'`（如降级到 v0.3）时先请求停止私有 socket，再用最多 15 秒核实所有活动中或正在退出的 worker 实例均已停止；查询失败或超时会使维护脚本报错。从 `0.5.0` 回退至 `0.4.0` 不满足 `lt '0.4.0~'`，不会停止计算套接字，仅由 `dpkg` 移除 `/usr/share/isg/compute-video-group.conf` 并按本机策略重启活动服务（若管理员手动启用过 `/etc/systemd/system/isg-compute@.service.d/video-group.conf`，不再需要时请手动移除并执行 `systemctl daemon-reload`）。

## 将运行中的系统降级到 v0.3

若站点策略拒绝停止私有 socket，或维护脚本无法确认 worker 已退出，v0.4+（含 v0.5）的卸载前脚本会报错。Ubuntu 24.04 上已复现一种回退行为。在站点拒绝停止正在运行的监听器时，dpkg 仍会尝试目标 v0.3 包的 `prerm failed-upgrade`。已发布的 v0.3 脚本在此分支返回成功，dpkg 可以继续替换文件，原监听器仍可能处于活动状态。

由已获站点所有者授权的管理员执行下面的命令。将示例路径替换为目标 Ubuntu 发行版的本地 v0.3 核心 DEB 绝对路径。主机已安装 `isg-gui` 时，在 `<<'SH'` 前追加同版本桌面 DEB 的绝对路径。命令先核验管理权限和站点停止策略。只有监听器已停止、运行时 socket 已消失且没有 worker 实例时才调用 apt。

```bash
sudo bash -eu -o pipefail -s -- /path/to/isg_0.3.0-1_ubuntu24.04_amd64.deb <<'SH'
[[ $(id -u) == 0 ]]
(( $# > 0 ))
for deb do [[ $deb == /* && -f $deb ]]; done
if [[ -x /usr/sbin/policy-rc.d ]]; then
    policy=0
    /usr/sbin/policy-rc.d isg-compute.socket stop || policy=$?
    case "$policy" in
        0|104) ;;
        *) echo "Site policy did not approve stopping isg-compute.socket ($policy)." >&2; exit 1 ;;
    esac
fi
timeout 30s deb-systemd-invoke stop isg-compute.socket
timeout 30s bash -eu -c '
    while :; do
        state=$(systemctl --system show --property=ActiveState --value isg-compute.socket)
        workers=$(systemctl --system list-units --all --plain --no-legend --no-pager "isg-compute@*.service")
        if [[ $state == inactive && -z $workers && ! -e /run/isg-compute/worker.sock && ! -L /run/isg-compute/worker.sock ]]; then
            exit 0
        fi
        sleep 1
    done'
exec apt-get -y --no-remove --allow-downgrades install "$@"
SH
```

## 独立模拟示例

已安装 Python 3 时，有写入权限的用户可以在临时目录中运行独立模拟示例。示例启动并清理自己的模拟器和控制进程。

```sh
bash /usr/share/doc/isg/examples/sim-v04.sh
```
