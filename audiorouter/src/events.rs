//! 后台事件源：把服务线程推送的状态写回控制器，并请求一次重绘。
//!
//! 设备枚举、路由启停都在服务线程里完成。服务线程把状态快照推过来，
//! 这里只负责把它写回控制器并触发 UI 重绘。
//!
//! 现在是同进程内的线程间调用（以前是跨进程管道），所以不需要再绕
//! 「连接建立之后再填控制器」的占位逻辑。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use app_core::bus::ServerMessage;
use app_core::controller::AppController;
use parking_lot::Mutex;

/// 跨线程的重绘请求句柄。
///
/// windows-reactor 0.101 是消息驱动的声明式模型：组件状态只在
/// `update()` 收到消息后才会改变，进而触发一次重新渲染。
/// 后台线程（服务线程、更新检查线程）想刷新界面，就得往组件的消息队列里
/// 投递一条消息 —— 这就是本类型的作用。
///
/// 句柄本身不认识组件的消息类型：组件在 `view()` 里注册一个回调
/// （`attach`），回调负责把「需要刷新」翻译成组件自己的消息；
/// 之后任何线程调用 `request()` 即可触发一次重绘。
/// 「投递刷新消息」的回调类型：UI 线程注册，任意线程调用。
type RenderRequester = Arc<dyn Fn(u64) + Send + Sync>;

#[derive(Clone, Default)]
pub struct RenderSignal {
    counter: Arc<AtomicU64>,
    requester: Arc<Mutex<Option<RenderRequester>>>,
}

impl RenderSignal {
    /// 注册「投递刷新消息」的回调（UI 线程上创建）。
    ///
    /// 回调在 UI 线程之外也可能被调用，因此它必须能跨线程发送消息；
    /// 消息本身在组件线程上构造，所以消息类型不必是 `Send`。
    pub fn attach(&self, requester: impl Fn(u64) + Send + Sync + 'static) {
        *self.requester.lock() = Some(Arc::new(requester));
    }

    /// 请求一次 UI 重绘（可从任意线程调用）。
    pub fn request(&self) {
        let requester = self.requester.lock().clone();
        let Some(requester) = requester else {
            // UI 还没挂载，等下一次状态推送或者首帧渲染即可。
            return;
        };
        let next = self.counter.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        requester(next);
    }
}

/// 创建服务状态回调：写回控制器 + 请求重绘。
///
/// 回调运行在**服务线程**上（不是 UI 线程），所以它必须自己保证线程安全：
/// 控制器用互斥量保护，重绘请求由 reactor 负责 marshal 到 UI 线程。
pub fn make_service_callback(
    controller: Arc<Mutex<AppController>>,
    render: RenderSignal,
) -> Arc<dyn Fn(ServerMessage) + Send + Sync + 'static> {
    Arc::new(move |msg| match msg {
        ServerMessage::State(snapshot) => {
            {
                let mut c = controller.lock();
                c.apply_service_state(*snapshot);
            }
            render.request();
        }
    })
}
