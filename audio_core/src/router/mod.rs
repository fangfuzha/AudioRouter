//! Audio router module.
//!
//! Handles routing audio from a source device to target devices with configurable
//! channel mixing modes.

mod config;
mod state;
mod worker;

pub use config::{ChannelMode, RouterConfig, RouterTarget};
pub use state::RouterState;
pub use worker::WorkerEvent;

use anyhow::{Result, anyhow};
use parking_lot::{Mutex, RwLock};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

/// Main router interface for audio routing operations.
#[derive(Debug, Clone)]
pub struct Router {
    inner: Arc<RwLock<RouterState>>,
    /// 事件订阅者列表：worker 产生事件时同时转发给这些订阅者，
    /// 让 GUI 可以用阻塞接收代替定时轮询来感知状态变化。
    subscribers: Arc<Mutex<Vec<mpsc::Sender<WorkerEvent>>>>,
}

/// 音频包回调类型（与 worker.rs 中的定义一致）。None 表示调用方不要
/// PCM 数据，worker 将跳过 f32 转换热路径。
type PacketCallback = dyn Fn(&[f32], u32, u16) + Send + Sync;

impl Router {
    /// Creates a new router instance.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(RouterState::default())),
            subscribers: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Starts routing with a callback to receive captured PCM frames.
    ///
    /// This spawns a worker thread that runs WASAPI capture+render operations.
    ///
    /// # Arguments
    /// * `cfg` - Routing configuration
    /// * `cb` - Callback function receiving PCM frames (samples, sample_rate, channels)
    ///
    /// # Errors
    /// Returns an error if router is already running or if WASAPI setup fails.
    pub fn start_with_callback<F>(&self, cfg: RouterConfig, cb: Arc<F>) -> Result<()>
    where
        F: Fn(&[f32], u32, u16) + Send + Sync + 'static,
    {
        self.start_inner(cfg, Some(cb))
    }

    /// 启动 worker 的公共实现。cb 为 None 时 worker 跳过 f32 转换热路径
    /// （渲染走原始字节直拷），Some 时每包把 PCM 转成 f32 交给回调。
    fn start_inner(&self, cfg: RouterConfig, cb: Option<Arc<PacketCallback>>) -> Result<()> {
        {
            let mut st = self.inner.write();
            if st.running {
                return Err(anyhow!("router already running"));
            }
            st.running = true;
            st.cfg = cfg.clone();
        }

        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let cfg_for_worker = cfg.clone();
        let subscribers = Arc::clone(&self.subscribers);

        let handle = thread::spawn(move || {
            worker::run_worker(cfg_for_worker, cb, stop_rx, ready_tx, event_tx, subscribers)
        });

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                let mut st = self.inner.write();
                st.worker_stop_tx = Some(stop_tx);
                st.worker_join = Some(handle);
                st.worker_event_rx = Some(std::sync::Mutex::new(event_rx));
                Ok(())
            }
            Ok(Err(e)) => {
                let join_error = match handle.join() {
                    Ok(Ok(())) => None,
                    Ok(Err(joined)) => Some(joined),
                    Err(panic) => Some(anyhow!("Worker thread panicked: {:?}", panic)),
                };
                self.reset_state();
                Err(join_error.unwrap_or(e))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = stop_tx.send(());
                self.reset_state();
                Err(anyhow!("router worker did not report readiness in time"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let join_error = match handle.join() {
                    Ok(Ok(())) => anyhow!("router worker exited before reporting readiness"),
                    Ok(Err(e)) => e,
                    Err(panic) => anyhow!("Worker thread panicked: {:?}", panic),
                };
                self.reset_state();
                Err(join_error)
            }
        }
    }

    /// Starts routing without exposing captured PCM frames.
    ///
    /// Worker skips the f32 conversion hot path entirely: rendering copies raw
    /// bytes via `copy_with_channel_mode`, so the conversion would be pure
    /// per-packet overhead (~19KB/packet at 48kHz/stereo/f32).
    ///
    /// Prefer `start_with_callback` if you need to process the audio frames.
    pub fn start(&self, cfg: RouterConfig) -> Result<()> {
        self.start_inner(cfg, None)
    }

    /// Stops the router and waits for the worker thread to exit.
    ///
    /// # Errors
    /// Returns an error if router is not running.
    pub fn stop(&self) -> Result<()> {
        let (tx, handle) = {
            let mut st = self.inner.write();
            if !st.running {
                return Err(anyhow!("router not running"));
            }
            (st.worker_stop_tx.take(), st.worker_join.take())
        };

        if let Some(tx) = tx {
            let _ = tx.send(());
        }

        let result = if let Some(handle) = handle {
            match handle.join() {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(anyhow!("Worker thread error: {:?}", e)),
                Err(e) => Err(anyhow!("Worker thread panicked: {:?}", e)),
            }
        } else {
            Ok(())
        };

        self.reset_state();

        result?;

        Ok(())
    }

    /// Returns whether the router is currently running.
    pub fn is_running(&self) -> bool {
        self.inner.read().running
    }

    /// 订阅 worker 事件。
    ///
    /// 返回的 Receiver 收到 worker 的完整事件流，但可以阻塞接收：
    /// GUI 侧用一个后台线程 recv()，事件到达时立刻触发重绘，
    /// 无需再用定时器轮询。
    ///
    /// 订阅者通道无界，订阅者长时间不读也不会阻塞 worker；
    /// 接收端被 drop 后，worker 会自动移除该订阅者。
    pub fn subscribe(&self) -> mpsc::Receiver<WorkerEvent> {
        let (tx, rx) = mpsc::channel();
        self.subscribers.lock().push(tx);
        rx
    }

    fn reset_state(&self) {
        let mut st = self.inner.write();
        st.running = false;
        st.cfg = RouterConfig::default();
        st.worker_stop_tx = None;
        st.worker_join = None;
        st.worker_event_rx = None;
    }
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com_service::device::{get_all_output_devices, get_default_output_device};
    use std::time::Duration;
    use tokio::time::sleep;

    #[tokio::test]
    #[ignore = "requires real Windows audio devices"]
    async fn test_clone_default_to_all_outputs() {
        // 1. Get default output device as source
        let default_dev = get_default_output_device().expect("failed to get default device");
        println!(
            "Source (Default): {} ({})",
            default_dev.friendly_name, default_dev.id
        );

        // 2. Get all output devices, filter out source as targets
        let all_devices = get_all_output_devices().expect("failed to get all devices");
        let target_ids: Vec<String> = all_devices
            .into_iter()
            .filter(|d| {
                d.id != default_dev.id && d.state == crate::com_service::device::DeviceState::Active
            })
            .map(|d| d.id)
            .collect();

        if target_ids.is_empty() {
            println!("No other active output devices found to clone to. Skipping test execution.");
            return;
        }

        println!("Target Devices Count: {}", target_ids.len());
        for tid in &target_ids {
            println!(" - Target ID: {}", tid);
        }

        // 3. Configure Router
        let config = RouterConfig {
            source_device_id: Some(default_dev.id),
            targets: target_ids
                .into_iter()
                .map(|device_id| RouterTarget {
                    device_id,
                    channel_mode: ChannelMode::Stereo,
                })
                .collect(),
        };

        let router = Router::new();

        // 4. Define callback to monitor data flow
        let data_received = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let energy_detected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let data_received_cb = data_received.clone();
        let energy_detected_cb = energy_detected.clone();

        let cb = Arc::new(move |samples: &[f32], _sr: u32, _ch: u16| {
            if !samples.is_empty() {
                data_received_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                // Check if any sample is significantly non-zero (simple energy check)
                for &s in samples {
                    if s.abs() > 0.0001 {
                        energy_detected_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                        break;
                    }
                }
            }
        });

        // 5. Start routing
        router
            .start_with_callback(config, cb)
            .expect("failed to start router");
        assert!(router.is_running());

        // 6. Run for a period (e.g., 5 seconds)
        sleep(Duration::from_secs(5)).await;

        // 7. Stop and verify
        println!("Stopping router...");
        router.stop().expect("failed to stop router");
        assert!(!router.is_running());

        if energy_detected.load(std::sync::atomic::Ordering::SeqCst) {
            println!("Success: Non-silent audio data was captured and processed!");
        } else if data_received.load(std::sync::atomic::Ordering::SeqCst) {
            println!(
                "Notice: Audio packets were received, but they were all SILENT. Please ensure music is playing on the default output device."
            );
        } else {
            println!("Error: No audio packets were received at all.");
        }
    }
}
