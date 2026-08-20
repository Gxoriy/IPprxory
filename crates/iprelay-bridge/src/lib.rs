//! sing-box 桥接管理器（P2）。
//!
//! 把 vless / trojan / hysteria2 / shadowsocks 等非 http/socks5 节点委托给本机
//! sing-box 进程出网。设计：
//! - 每个需要桥接的节点分配一个固定本地 SOCKS5 端口（`listen_base_port + 序号`，按 id 排序求稳）；
//! - 为该节点生成一份 sing-box 配置（1 个 socks 入站 + 1 个对应协议出站），启动进程；
//! - 数据面把该节点当作 `127.0.0.1:bridge_port` 的 SOCKS5 上游转发（见 proto=Socks5 分支）。
//! - 无 sing-box 二进制时优雅降级：仅跳过启动并打日志，节点不进入调度快照。
//!
//! 进程存活检测用 `Child::try_wait`；崩溃后由下一次 reconcile 自动拉起。

pub mod translate;
pub use translate::to_singbox_outbound;

use iprelay_core::config::BridgeCfg;
use iprelay_core::types::Node;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

/// 单个桥接实例
pub struct Instance {
    pub port: u16,
    pub child: Child,
    pub cfg_path: PathBuf,
}

/// 桥接管理器
pub struct BridgeManager {
    cfg: BridgeCfg,
    data_dir: String,
    instances: Arc<Mutex<HashMap<String, Instance>>>,
}

/// 构造单个节点的完整 sing-box 配置（入站 socks + 出站 + direct + 独立 DNS）。
/// 纯函数，便于单测；`start_node` 调用它后落盘并启动进程。
fn build_singbox_config(
    mut outbound: Value,
    port: u16,
    log_path: &str,
    bind_interface: &str,
) -> Value {
    if let Some(o) = outbound.as_object_mut() {
        o.insert("tag".into(), json!("proxy"));
        if !bind_interface.is_empty() {
            o.insert("bind_interface".into(), json!(bind_interface));
        }
    }
    json!({
        "inbounds": [{
            "type": "socks",
            "listen": "127.0.0.1",
            "listen_port": port,
            "sniff": false,
        }],
        "outbounds": [
            outbound,
            // direct 出站供 DNS 解析使用，走物理网卡绕过 Clash TUN
            { "type": "direct", "tag": "direct" },
        ],
        // auto_detect_interface 让 sing-box 自动绑定物理网卡，
        // 配合「生成期用 DoH 把 server 域名解析为真实 IP」绕过 Clash TUN / fake-ip。
        // default_domain_resolver 仅作兜底（极少数 DoH 解析失败的域名才会走到这里）。
        "route": {
            "auto_detect_interface": true,
            "default_domain_resolver": "dns-cf",
        },
        // 兜底 DNS（sing-box 1.12+ 新版 server 格式）：仅当 server 仍是域名时用于解析。
        // 不设 detour：sing-box 1.13 视 "detour 到空 direct" 为非法；
        // auto_detect_interface 已让 DNS 查询绑定物理网卡。
        "dns": {
            "servers": [
                { "type": "udp", "tag": "dns-cf", "server": "1.1.1.1" },
                { "type": "udp", "tag": "dns-gg", "server": "8.8.8.8" },
            ],
            "strategy": "prefer_ipv4",
        },
        "log": { "level": "info", "output": log_path },
    })
}

/// 通过 DoH（DNS over HTTPS）把代理服务器域名解析为真实 IPv4。
///
/// **为什么不用系统 DNS / sing-box 内置 DNS**：本机开着 Clash TUN + fake-ip，
/// 系统 DNS 会把任何域名解析成 `198.18.x.x` 假 IP；sing-box 内置 DNS（1.1.1.1/8.8.8.8）
/// 在大陆网络下 UDP 53 到境外被墙而超时。两条路都拿不到真实 IP → 桥接隧道建不起来。
///
/// DoH 走的是普通 HTTPS（Clash 不会伪造其响应），能拿到真实 IP。解析成功后由调用方
/// 把真实 IP 写进 sing-box 的 `server` 字段，配合 `auto_detect_interface` 让 sing-box
/// 直连物理网卡绕过 Clash TUN，隧道即可稳定建立。
async fn resolve_real_ip(host: &str) -> Option<String> {
    const DOH: &[&str] = &[
        "https://dns.google/resolve?name={H}&type=A",
        "https://dns.alidns.com/resolve?name={H}&type=A",
    ];
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()?;
    for ep in DOH {
        let url = ep.replace("{H}", host);
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(_) => continue,
        };
        let val: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => continue,
        };
        // Status==0 表示成功；取第一条 A 记录（IPv4）
        if val.get("Status").and_then(|s| s.as_i64()) != Some(0) {
            continue;
        }
        if let Some(answers) = val.get("Answer").and_then(|a| a.as_array()) {
            for a in answers {
                if a.get("type").and_then(|t| t.as_i64()) == Some(1) {
                    if let Some(data) = a.get("data").and_then(|d| d.as_str()) {
                        if data.parse::<Ipv4Addr>().is_ok() {
                            return Some(data.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

impl BridgeManager {
    pub fn new(cfg: BridgeCfg, data_dir: String) -> Arc<Self> {
        Arc::new(BridgeManager {
            cfg,
            data_dir,
            instances: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// 为需要桥接的节点分配本地端口（按 id 升序，稳定映射），写入 `node.bridge_port`。
    /// 仅在桥接启用时分配；禁用时清空 bridge_port，避免数据面误把节点当本地 socks5。
    pub fn assign_ports(&self, nodes: &mut [Node]) {
        if !self.cfg.enabled {
            for n in nodes.iter_mut() {
                if n.needs_bridge() {
                    n.bridge_port = None;
                }
            }
            return;
        }
        let mut bridged: Vec<&mut Node> = nodes.iter_mut().filter(|n| n.needs_bridge()).collect();
        bridged.sort_by(|a, b| a.id.cmp(&b.id));
        for (i, n) in bridged.into_iter().enumerate() {
            if i as u16 >= self.cfg.max_instances {
                tracing::warn!(id = %n.id, "桥接实例数超过 max_instances，放弃分配端口");
                n.bridge_port = None;
                continue;
            }
            n.bridge_port = Some(self.cfg.listen_base_port + i as u16);
        }
    }

    /// 依据当前节点全集，启动缺失的桥接实例、停止已无对应节点的实例。
    /// 返回 `node_id -> bridge_port` 映射（与 assign_ports 结果一致）。
    pub async fn reconcile(&self, nodes: &[Node]) -> HashMap<String, u16> {
        let mut ports: HashMap<String, u16> = HashMap::new();
        let mut to_start: Vec<&Node> = Vec::new();

        for n in nodes {
            if let Some(port) = n.bridge_port {
                ports.insert(n.id.clone(), port);
                // 已有且仍在跑则跳过
                let alive = {
                    let mut inst = self.instances.lock().await;
                    if let Some(ex) = inst.get_mut(&n.id) {
                        ex.port == port && child_running(&mut ex.child)
                    } else {
                        false
                    }
                };
                if !alive {
                    to_start.push(n);
                }
            }
        }

        for n in to_start {
            self.start_node(n).await;
        }

        // 停止已无对应节点的实例
        let live: Vec<String> = ports.keys().cloned().collect();
        let mut to_stop = Vec::new();
        {
            let inst = self.instances.lock().await;
            for id in inst.keys() {
                if !live.contains(id) {
                    to_stop.push(id.clone());
                }
            }
        }
        for id in to_stop {
            self.stop_node(&id).await;
        }
        ports
    }

    async fn start_node(&self, n: &Node) {
        let port = match n.bridge_port {
            Some(p) => p,
            None => return,
        };
        // 先停旧的（端口/配置可能变化）
        self.stop_node(&n.id).await;

        let raw = n.raw_config.as_ref().unwrap_or(&Value::Null);
        let mut outbound = match to_singbox_outbound(raw) {
            Some(o) => o,
            None => {
                tracing::warn!(id = %n.id, "节点协议无法翻译为 sing-box 出站，跳过桥接");
                return;
            }
        };

        // 把代理服务器域名解析为真实 IP（DoH），避免 Clash fake-ip / 境外 DNS 超时
        // 导致 sing-box 拿不到真实 IP、隧道建立失败。TLS SNI 走 tls.server_name，不受替换影响。
        let server_host = outbound
            .get("server")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string());
        if let Some(server) = server_host {
            if server.parse::<Ipv4Addr>().is_err() {
                match resolve_real_ip(&server).await {
                    Some(ip) => {
                        if let Some(o) = outbound.as_object_mut() {
                            o.insert("server".into(), json!(ip));
                            tracing::info!(id = %n.id, domain = %server, resolved = %ip, "代理服务器域名已解析为真实 IP");
                        }
                    }
                    None => tracing::warn!(
                        id = %n.id,
                        server = %server,
                        "DoH 解析代理服务器失败，沿用域名（可能受网络限制导致隧道无法建立）"
                    ),
                }
            }
        }

        let dir = self.cfg.config_dir.replace("{data_dir}", &self.data_dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(error = %e, "创建桥接配置目录失败");
            return;
        }
        let cfg_path = PathBuf::from(&dir).join(format!("{}.json", sanitize(&n.id)));
        let log_path = format!("{}/{}.log", dir, sanitize(&n.id));
        let sb_cfg = build_singbox_config(outbound, port, &log_path, &self.cfg.bind_interface);
        if let Err(e) = std::fs::write(&cfg_path, serde_json::to_string_pretty(&sb_cfg).unwrap_or_default()) {
            tracing::warn!(error = %e, path = %cfg_path.display(), "写入 sing-box 配置失败");
            return;
        }

        match Command::new(&self.cfg.binary_path)
            .arg("run")
            .arg("-c")
            .arg(&cfg_path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.instances.lock().await.insert(
                    n.id.clone(),
                    Instance {
                        port,
                        child,
                        cfg_path,
                    },
                );
                tracing::info!(id = %n.id, port = port, "sing-box 桥接实例已启动");
            }
            Err(e) => tracing::warn!(
                id = %n.id,
                error = %e,
                bin = %self.cfg.binary_path,
                "启动 sing-box 失败（确认 binary_path 指向可用 sing-box 二进制）"
            ),
        }
    }

    async fn stop_node(&self, id: &str) {
        let mut inst = self.instances.lock().await;
        if let Some(mut i) = inst.remove(id) {
            let _ = i.child.start_kill();
        }
    }

    /// 停止所有桥接实例（进程退出时调用）
    pub async fn stop_all(&self) {
        let ids: Vec<String> = {
            let inst = self.instances.lock().await;
            inst.keys().cloned().collect()
        };
        for id in ids {
            self.stop_node(&id).await;
        }
    }

    /// 当前运行中的实例数
    pub async fn running_count(&self) -> usize {
        let mut inst = self.instances.lock().await;
        let mut cnt = 0;
        for i in inst.values_mut() {
            if child_running(&mut i.child) {
                cnt += 1;
            }
        }
        cnt
    }
}

/// 子进程是否仍在运行
fn child_running(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(None))
}

/// 文件名安全化（节点 id 可能含特殊字符）
fn sanitize(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_has_dns_and_direct_to_bypass_clash_fakeip() {
        // 关键：生成的 sing-box 配置必须含独立 DNS + direct 出站，
        // 否则 server 域名被 Clash fake-ip 解析为 198.18.x.x → 拨号失败。
        let outbound = json!({
            "type": "hysteria2",
            "server": "a6.mhlnf.cn",
            "server_port": 19418,
            "password": "pw",
            "tls": { "enabled": true, "server_name": "www.bing.com", "insecure": true },
        });
        let cfg = build_singbox_config(outbound, 39000, "/tmp/x.log", "");

        // 代理出站带 tag=proxy
        let obs = cfg["outbounds"].as_array().unwrap();
        assert_eq!(obs[0]["tag"], "proxy");
        // 存在 direct 出站供 DNS 使用
        assert!(obs.iter().any(|o| o["type"] == "direct" && o["tag"] == "direct"));
        // route 有 default_domain_resolver 强制 sing-box 自行解析域名
        assert_eq!(cfg["route"]["auto_detect_interface"], true);
        assert_eq!(cfg["route"]["default_domain_resolver"], "dns-cf");
        // 独立 DNS（1.12+ 新版 server 格式），不设 detour（sing-box 1.13 视为非法）
        let servers = cfg["dns"]["servers"].as_array().unwrap();
        assert!(servers.iter().all(|s| s["type"] == "udp"));
        assert_eq!(cfg["dns"]["strategy"], "prefer_ipv4");
    }

    #[test]
    fn config_attaches_bind_interface_when_set() {
        let outbound = json!({ "type": "vless", "server": "1.2.3.4", "server_port": 443, "uuid": "u" });
        let cfg = build_singbox_config(outbound, 39001, "/tmp/y.log", "以太网");
        assert_eq!(cfg["outbounds"][0]["bind_interface"], "以太网");
    }
}
