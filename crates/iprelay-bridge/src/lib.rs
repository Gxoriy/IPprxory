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
use std::path::PathBuf;
use std::sync::Arc;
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
        let outbound = match to_singbox_outbound(raw) {
            Some(o) => o,
            None => {
                tracing::warn!(id = %n.id, "节点协议无法翻译为 sing-box 出站，跳过桥接");
                return;
            }
        };

        let dir = self.cfg.config_dir.replace("{data_dir}", &self.data_dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(error = %e, "创建桥接配置目录失败");
            return;
        }
        let cfg_path = PathBuf::from(&dir).join(format!("{}.json", sanitize(&n.id)));
        let log_path = format!("{}/{}.log", dir, sanitize(&n.id));
        // 出站对象加 tag，避免 json! 宏的 .. 展开兼容问题
        let mut outbound = outbound;
        if let Some(o) = outbound.as_object_mut() {
            o.insert("tag".into(), json!("proxy"));
        }
        let sb_cfg = json!({
            "inbounds": [{
                "type": "socks",
                "listen": "127.0.0.1",
                "listen_port": port,
                "sniff": false,
            }],
            "outbounds": [ outbound ],
            "log": { "level": "info", "output": log_path },
        });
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
