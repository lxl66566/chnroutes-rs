# chnroutes-rs

简体中文 | [English](./README_en.md)

[chnroutes](https://github.com/fivesheep/chnroutes) 的 Rust 版本。

- 按数据源本地缓存路由信息，缓存有效期为 1 天到 7 天
- 调用系统 API，快速（windows 1w 条写入仅需 30ms）

## 安装

有几种不同方法可以安装此程序，您可以选择其中**任意一种**。

- 在 [Releases](https://github.com/lxl66566/chnroutes-rs/releases) 中下载文件并解压，放入任意 `PATH` 环境变量声明的目录下。
- 使用 [bpm](https://github.com/lxl66566/bpm-rs)：
  ```sh
  bpm i https://github.com/lxl66566/chnroutes-rs -b chnroutes
  ```
- 使用 [scoop](https://scoop.sh/)：
  ```sh
  scoop bucket add absx https://github.com/absxsfriends/scoop-bucket
  scoop install chnroutes-rs
  ```
- 使用 cargo（从源码编译）：
  ```sh
  cargo install chnroutes --features bin
  ```
  或 [cargo-binstall](https://github.com/cargo-bins/cargo-binstall)：
  ```sh
  cargo binstall chnroutes
  ```

## 使用

### Cli

```sh
chnroutes export -p windows                # 导出路由表操作脚本（不推荐使用）
chnroutes export -p linux -o ./scripts     # 导出到指定目录，默认为当前目录
chnroutes up                               # 写入路由表项
chnroutes down                             # 移除路由表项
```

由于在 `up` 和 `down` 时直接调用系统 API，速度非常快，建议直接使用此方式，无需执行导出的脚本。此方式需要管理员/root 权限。`up` 与 `down` 同时处理 IPv4 与 IPv6 路由（内置 APNIC 快照聚合后包含 5492 条 IPv4 与 2012 条 IPv6 前缀）。

`-s/--source` 是全局参数，可写在子命令前或后，例如 `chnroutes export -p windows -s apnic`。

`export` 支持 `linux`、`mac`、`windows`、`android`、`openvpn` 五个平台，输出文件写入 `-o/--output` 指定的目录（默认为当前目录）：

- `windows`：生成 `up.bat` 与 `down.bat`，行尾为 CRLF
- `linux`、`mac`、`android`：生成 `up.sh` 与 `down.sh`，在 Unix 上会直接设置 0755 权限；导出到同一目录时同名文件互相覆盖，建议按平台分别指定 `-o` 目录
- `openvpn`：生成 `openvpn_conf.txt`，将其内容追加到 OpenVPN 配置文件。配置中需要设置 `max-routes N`（`N` 不小于导出的路由条数），否则 OpenVPN 无法加载完整列表

导出的脚本只包含 IPv4 路由，IPv6 前缀会被忽略。

`down` 优先删除同一数据源上次成功 `up` 时记录的前缀集合（快照保存在缓存目录中），数据源在此期间发生变化时也能清除旧前缀；没有快照时删除当前数据源列表中的前缀。

### Lib

查看 [examples](./examples)

## 数据源

`-s/--source` 可选四个数据源：

| `--source` | 覆盖 | 缓存有效期 | 上游 | 许可证 |
| --- | --- | --- | --- | --- |
| `apnic`（默认） | IPv4 + IPv6 | 7 天 | <https://ftp.apnic.net/apnic/stats/apnic/delegated-apnic-latest> | APNIC 数据 |
| `chnroutes2` | IPv4 | 1 天 | <https://raw.githubusercontent.com/misakaio/chnroutes2/master/chnroutes.txt> | CC-BY-SA-4.0 |
| `geoip` | IPv4 + IPv6 | 1 天 | <https://raw.githubusercontent.com/Loyalsoldier/geoip/release/text/cn.txt> | CC-BY-SA-4.0 |
| `china-operator-ip` | IPv4 | 1 天 | <https://raw.githubusercontent.com/gaoyifan/china-operator-ip/ip-lists/china.txt> | MIT |

每个数据源返回的前缀都会先排序、去重并聚合成最小的不重叠 CIDR 集合，`up`、`down` 与导出脚本使用的都是聚合后的结果。

缓存按数据源分文件保存在用户缓存目录：Linux 与 Windows 为 `$XDG_CACHE_HOME/chnroutes`（默认 `~/.cache/chnroutes`），macOS 为 `~/Library/Caches/chnroutes`，无法确定用户目录时退回系统临时目录。`up` 记录的已应用前缀快照也保存在该目录。抓取失败时不会写入缓存。

`apnic` 抓取失败或返回空数据时使用编译时打包的快照，程序照常可用；其余三个数据源抓取失败时直接报错。

chnroutes2 与 geoip 的数据遵循 CC-BY-SA-4.0，再分发时需要署名并以相同许可证共享；china-operator-ip 遵循 MIT 许可证。

## TODO

- [x] 换源（已支持 APNIC、chnroutes2、geoip、china-operator-ip 四个数据源）
  - https://github.com/misakaio/chnroutes2
  - https://github.com/Loyalsoldier/geoip
  - https://github.com/gaoyifan/china-operator-ip
- [ ] other region support
