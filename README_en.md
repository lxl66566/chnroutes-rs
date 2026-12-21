# chnroutes-rs

[简体中文](./README.md) | English

RIIR version of [chnroutes](https://github.com/fivesheep/chnroutes).

- Routing information cached locally per source, cache lifetime from 1 to 7 days
- Calls the system API, fast (windows 1w writes in 30ms)

## Installation

There are several different ways to install chnroutes, you can choose **any of them**.

- Download the file from [Releases](https://github.com/lxl66566/chnroutes-rs/releases), unzip it, and put it in any directory in `PATH` env.
- Using [bpm](https://github.com/lxl66566/bpm-rs):
  ```sh
  bpm i https://github.com/lxl66566/chnroutes-rs -b chnroutes
  ```
- Using [scoop](https://scoop.sh/):
  ```sh
  scoop bucket add absx https://github.com/absxsfriends/scoop-bucket
  scoop install chnroutes-rs
  ```
- Using cargo (compile from source code):
  ```sh
  cargo install chnroutes --features bin
  ```
  or [cargo-binstall](https://github.com/cargo-bins/cargo-binstall):
  ```sh
  cargo binstall chnroutes
  ```

## Usage

### Cli

```sh
chnroutes export -p windows                # Export routing table manipulation scripts (not recommended)
chnroutes export -p linux -o ./scripts     # Export into a directory, defaults to the current directory
chnroutes up                               # Write routing table items.
chnroutes down                             # Remove routing table items.
```

Since the system API is called directly during `up` and `down` and is very fast, it is recommended to use this method directly; there is no need to run the exported scripts. It needs Administrator/root permission. `up` and `down` handle both IPv4 and IPv6 routes (the bundled APNIC snapshot contains 5492 IPv4 and 2012 IPv6 prefixes after aggregation).

`-s/--source` is a global option and can be placed before or after the subcommand, for example `chnroutes export -p windows -s apnic`.

`export` supports the platforms `linux`, `mac`, `windows`, `android` and `openvpn`, and writes files into the directory given by `-o/--output` (defaults to the current directory):

- `windows`: writes `up.bat` and `down.bat` with CRLF line endings
- `linux`, `mac`, `android`: write `up.sh` and `down.sh` and set mode 0755 on Unix; exporting several platforms into the same directory overwrites the shared file names, so pass a separate `-o` directory per platform
- `openvpn`: writes `openvpn_conf.txt`, which is appended to the OpenVPN config file. The config needs `max-routes N` (`N` at least the number of exported routes), otherwise OpenVPN cannot load the full list

Exported scripts contain IPv4 routes only; IPv6 prefixes are skipped.

`down` removes the prefixes recorded by the last successful `up` for the same source (the snapshot is kept in the cache directory), so prefixes dropped from the source in the meantime are still removed. When no snapshot exists it removes the prefixes from the current source list.

### Lib

View [examples](./examples)

## IP sources

`-s/--source` accepts four sources:

| `--source` | Covers | Cache lifetime | Upstream | License |
| --- | --- | --- | --- | --- |
| `apnic` (default) | IPv4 + IPv6 | 7 days | <https://ftp.apnic.net/apnic/stats/apnic/delegated-apnic-latest> | APNIC data |
| `chnroutes2` | IPv4 | 1 day | <https://raw.githubusercontent.com/misakaio/chnroutes2/master/chnroutes.txt> | CC-BY-SA-4.0 |
| `geoip` | IPv4 + IPv6 | 1 day | <https://raw.githubusercontent.com/Loyalsoldier/geoip/release/text/cn.txt> | CC-BY-SA-4.0 |
| `china-operator-ip` | IPv4 | 1 day | <https://raw.githubusercontent.com/gaoyifan/china-operator-ip/ip-lists/china.txt> | MIT |

The prefixes returned by every source are sorted, deduplicated and aggregated into the smallest disjoint set of CIDR blocks. `up`, `down` and the exported scripts all use the aggregated result.

Each source keeps its own file in the per-user cache directory: `$XDG_CACHE_HOME/chnroutes` on Linux and Windows (defaults to `~/.cache/chnroutes`), `~/Library/Caches/chnroutes` on macOS, falling back to the system temp directory when no user directory can be resolved. The snapshot of applied prefixes written by `up` is stored there as well. A failed fetch is never written to the cache.

When the `apnic` fetch fails or returns no records, the snapshot bundled at build time is used and the command still works. The other three sources report an error on fetch failure.

The chnroutes2 and geoip lists are licensed under CC-BY-SA-4.0, so redistribution requires attribution and the same license; china-operator-ip is licensed under MIT.

## TODO

- [x] Source selection (APNIC, chnroutes2, geoip and china-operator-ip are supported)
  - https://github.com/misakaio/chnroutes2
  - https://github.com/Loyalsoldier/geoip
  - https://github.com/gaoyifan/china-operator-ip
- [ ] other region support
