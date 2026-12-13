use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

use app_core::window_placement::WindowRect;
use parking_lot::Mutex;
use windows_reactor::WindowPlacement;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, S_OK, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_OEM_COMMA, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CallWindowProcW, DefWindowProcW, EnumWindows, FlashWindowEx,
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowPlacement, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx,
    FLASHWINFO, FLASHW_ALL, GWLP_WNDPROC, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_MAXIMIZE, SW_RESTORE,
    SW_SHOW, WH_KEYBOARD_LL, WINDOWPLACEMENT, WM_APP, WM_CLOSE, WM_EXITSIZEMOVE, WM_KEYDOWN,
    WM_KEYUP, WM_NCDESTROY, WM_SETTINGCHANGE, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// `SC_KEYMENU`：Alt（或 F10）触发的系统菜单命令。
const SC_KEYMENU: usize = 0xF100;

/// 主窗口标题。
///
/// 两处靠它隐式耦合：`ui_host` 建窗口时设置标题，本模块在 `EnumWindows`
/// 回调里按标题认出主窗口。提为常量后改标题只需改这一处——否则窗口查找
/// 会静默失效（找不到窗口 → 托盘显示 / Ctrl+W 全部失灵）。
pub const APP_WINDOW_TITLE: &str = "AudioRouter";

static CACHED_HWND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// 主窗口句柄（钩好之后记住，避免每帧重新枚举窗口）。
static MAIN_HOOKED_HWND: AtomicUsize = AtomicUsize::new(0);

/// 自定义消息：显示主窗口（托盘 / 热键线程投递，UI 线程执行）。
const WM_APP_SHOW: u32 = WM_APP + 11;
/// 自定义消息：隐藏主窗口。
const WM_APP_HIDE: u32 = WM_APP + 12;

/// 窗口「应当可见」的期望状态。
///
/// 托盘线程写、UI 线程读：窗口还没创建时（托盘模式下压根没起 UI 线程）
/// 也得把意图记下来，窗口一就绪就按它决定首帧显不显示。
static WANT_VISIBLE: AtomicBool = AtomicBool::new(true);
/// 「关闭到托盘」开关。服务线程从配置里读到后写进来，窗口过程据此决定
/// WM_CLOSE 是「藏起来」还是「真的关掉」。
static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(true);

/// 最多同时记录多少个被子类化的窗口（主窗口 + 键盘焦点窗口）。
const MAX_SUBCLASSED: usize = 8;

/// 已被子类化的窗口及其**原始**窗口过程登记表。
///
/// 必须按窗口句柄逐个记录，不能用「主窗口一个槽位、键盘焦点窗口另一个
/// 槽位」这种固定槽位：同一个窗口被二次子类化时，`SetWindowLongPtrW`
/// 返回的是我们自己刚装上去的 `subclass_wndproc`，一旦把它当成「原始
/// 窗口过程」保存下来，该窗口之后的每一条消息都会让窗口过程无限递归，
/// 栈溢出后进程以 STATUS_FATAL_USER_CALLBACK_EXCEPTION(0xc000041d) 崩溃。
///
/// 隐藏再显示窗口时，WinUI 3 的键盘焦点窗口会重建，焦点切回原窗口就会
/// 触发二次子类化——这正是崩溃的触发路径。
///
/// 登记（`record`）用 CAS 预留槽位，多个线程同时登记不会互相覆盖；
/// 回收（`forget`）会移动表内元素，只在 UI 线程上调用。
struct SubclassRegistry {
    count: AtomicUsize,
    hwnds: [AtomicUsize; MAX_SUBCLASSED],
    origs: [AtomicUsize; MAX_SUBCLASSED],
}

impl SubclassRegistry {
    const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            hwnds: [const { AtomicUsize::new(0) }; MAX_SUBCLASSED],
            origs: [const { AtomicUsize::new(0) }; MAX_SUBCLASSED],
        }
    }

    /// 查找窗口对应的槽位。
    fn slot(&self, hwnd: usize) -> Option<usize> {
        let count = self.count.load(Ordering::SeqCst).min(MAX_SUBCLASSED);
        (0..count).find(|&i| self.hwnds[i].load(Ordering::SeqCst) == hwnd)
    }

    /// 查出窗口自己的原始窗口过程。
    fn lookup(&self, hwnd: usize) -> Option<usize> {
        let slot = self.slot(hwnd)?;
        let orig = self.origs[slot].load(Ordering::SeqCst);
        (orig != 0).then_some(orig)
    }

    /// 记录「窗口 → 原始窗口过程」。
    ///
    /// 已经记过的窗口**保留最初**的原始窗口过程，不允许被后来的调用覆盖：
    /// 覆盖成我们自己的过程就会让窗口过程无限递归。
    fn record(&self, hwnd: usize, orig: usize) -> bool {
        if self.slot(hwnd).is_some() {
            return true;
        }
        // CAS 预留槽位：并发登记时不会互相覆盖（曾经用「读 count 再写
        // count+1」，两个线程会抢到同一个槽位，把彼此的记录冲掉）。
        let mut count = self.count.load(Ordering::SeqCst);
        loop {
            if count >= MAX_SUBCLASSED {
                return false;
            }
            match self.count.compare_exchange_weak(
                count,
                count + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    self.hwnds[count].store(hwnd, Ordering::SeqCst);
                    self.origs[count].store(orig, Ordering::SeqCst);
                    return true;
                }
                Err(actual) => count = actual,
            }
        }
    }

    /// 丢弃窗口的记录（窗口销毁时调用）。
    fn forget(&self, hwnd: usize) {
        let Some(slot) = self.slot(hwnd) else {
            return;
        };
        let count = self.count.load(Ordering::SeqCst);
        if count == 0 {
            return;
        }
        let last = count - 1;
        if slot != last {
            self.hwnds[slot].store(self.hwnds[last].load(Ordering::SeqCst), Ordering::SeqCst);
            self.origs[slot].store(self.origs[last].load(Ordering::SeqCst), Ordering::SeqCst);
        }
        self.hwnds[last].store(0, Ordering::SeqCst);
        self.origs[last].store(0, Ordering::SeqCst);
        self.count.store(last, Ordering::SeqCst);
    }
}

/// 全局登记表。生产代码只在 UI 线程（渲染回调与窗口过程）上访问它。
static REGISTRY: SubclassRegistry = SubclassRegistry::new();

/// 快捷键捕获的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureResult {
    /// 捕获成功：规范化的快捷键字符串，例如 Ctrl+Alt+M。
    Captured(String),
    /// 按下的组合里没有修饰键，Windows 不接受这种全局快捷键。
    NeedsModifier,
}

/// 键盘快捷键触发的导航动作（窗口过程 → UI 组件）。
///
/// 窗口过程跑在 UI 线程上，但导航状态属于组件；这里只把「用户按了哪个
/// 快捷键」翻译成动作，组件收到后再决定怎么改状态，沿用 CAPTURE_LISTENER
/// 的「窗口过程只回调、不碰 UI 状态」模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavShortcut {
    /// Ctrl+, ：打开设置页。
    OpenSettings,
    /// Esc：从设置页返回。
    Back,
}

/// 是否处于「等待用户按下组合键」的捕获状态。
static HOTKEY_CAPTURE_ARMED: AtomicBool = AtomicBool::new(false);
/// 捕获结果：由窗口过程写入，UI 线程取走。
static CAPTURE_RESULT: Mutex<Option<CaptureResult>> = Mutex::new(None);
/// 捕获到快捷键后的回调（用来请求一次 UI 重绘）。
static CAPTURE_LISTENER: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
/// 系统主题变化时的回调（用来请求一次 UI 重绘）。
///
/// `WM_SETTINGCHANGE` 在窗口过程（UI 线程）里到达，重绘请求必须交回组件线程，
/// 所以沿用 CAPTURE_LISTENER 的做法：窗口过程只负责调用回调，不直接碰 UI 状态。
static THEME_LISTENER: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
/// 导航快捷键的回调类型：只在 UI 线程上调用，因此不要求 Send + Sync。
type NavListener = Rc<dyn Fn(NavShortcut)>;

// 导航快捷键（Ctrl+, / Esc）的回调：窗口过程收到按键后交给组件处理。
//
// 与上面两个监听器不同，这里用 thread_local 而不是 static Mutex：回调
// 捕获的 LocalSender 不是 Send + Sync，放不进全局静态量。窗口过程与
// 组件都跑在 UI 线程上，按线程保存即可满足同样的通信需求。
thread_local! {
    static NAV_LISTENER: RefCell<Option<NavListener>> = const { RefCell::new(None) };
}
/// 录制期间安装的低级键盘钩子句柄（0 表示没装）。
static CAPTURE_HOOK: AtomicUsize = AtomicUsize::new(0);
/// 录制期间自己累计的修饰键状态。
static CAPTURE_MODIFIERS: AtomicU32 = AtomicU32::new(0);
/// 键盘焦点所在窗口（WinUI 3 用一个隐藏窗口接收键盘输入）。
static KEYBOARD_HWND: AtomicUsize = AtomicUsize::new(0);
unsafe extern "system" fn enum_callback(hwnd: HWND, _lparam: LPARAM) -> i32 {
    // 只认本进程的窗口：别的进程也可能有一个叫 AudioRouter 的窗口，
    // 认错了会拿 SetWindowLongPtrW 去子类化**别人的窗口**。
    let mut owner_pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut owner_pid);
    if owner_pid != GetCurrentProcessId() {
        return 1;
    }

    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
    if len > 0 {
        let text = String::from_utf16_lossy(&buf[..len as usize]);
        if text == APP_WINDOW_TITLE {
            CACHED_HWND.store(hwnd, Ordering::SeqCst);
            return 0;
        }
    }
    1
}

/// 判断某个窗口是不是主窗口。
///
/// 键盘焦点窗口（WinUI 3 的隐藏输入窗口）也挂着同一个子类钩子，
/// 托盘 / 热键的消息只该由主窗口处理。
fn is_main_window(hwnd: HWND) -> bool {
    let cached = CACHED_HWND.load(Ordering::SeqCst);
    !cached.is_null() && std::ptr::eq(cached, hwnd)
}

fn find_hwnd() -> Option<HWND> {
    let cached = CACHED_HWND.load(Ordering::SeqCst);
    if !cached.is_null() {
        unsafe {
            // 句柄还有没有效用 IsWindow 判断，可见性用 IsWindowVisible 判断。
            // 窗口隐藏时 IsWindow 依然为真，句柄是稳定标识，没必要重新枚举
            // （否则隐藏期间每次调用都要全量 EnumWindows）。
            if IsWindow(cached) != 0 {
                return Some(cached);
            }
        }
    }

    CACHED_HWND.store(std::ptr::null_mut(), Ordering::SeqCst);
    unsafe {
        EnumWindows(Some(enum_callback), 0);
    }
    let found = CACHED_HWND.load(Ordering::SeqCst);
    if !found.is_null() {
        Some(found)
    } else {
        None
    }
}

/// 配置里的 backdrop → DWM 系统背景材质（DWMWA_SYSTEMBACKDROP_TYPE 的取值）。
///
/// 纯函数：只查表，三个变体各一条断言在单测里覆盖。WinUI 的
/// WindowVisuals.backdrop 只作用于**内容区**，标题栏由 DWM 绘制、两套枚举
/// 各走各的，映射错了标题栏就会和内容区对不上。
pub fn backdrop_dwm_value(backdrop: config::config::Backdrop) -> i32 {
    match backdrop {
        config::config::Backdrop::Mica => DWMSBT_MAINWINDOW,
        config::config::Backdrop::MicaAlt => DWMSBT_TABBEDWINDOW,
        config::config::Backdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
    }
}

/// 把标题栏材质同步为指定 backdrop。
///
/// WinUI 的 backdrop 声明只覆盖内容区，标题栏材质由 DWM 按窗口创建时的
/// 默认值（Mica）绘制、不会跟着内容区变——这就是「切换 backdrop 后标题栏
/// 一直停在 Mica」的根因。这里显式调 DwmSetWindowAttribute
/// （DWMWA_SYSTEMBACKDROP_TYPE）把标题栏一起改掉。
///
/// 返回值：窗口存在并已下发（无论 DWM 成败）→ true；窗口还没创建
/// （托盘模式下可能压根没起窗口）→ false，由调用方稍后重试。
/// DWM 失败（Windows 10 不支持属性 38、窗口尚未初始化完）只记一条
/// log::debug!，绝不 panic——标题栏材质是锦上添花，不能拖累启动。
pub fn apply_titlebar_backdrop(backdrop: config::config::Backdrop) -> bool {
    let Some(hwnd) = find_hwnd() else {
        // 窗口尚未创建：安静跳过，等窗口就绪后由调用方重试。
        return false;
    };
    let value = backdrop_dwm_value(backdrop);
    // SAFETY: DwmSetWindowAttribute 是 dwmapi 的属性写入；value 是本函数栈上的
    // i32，属性 38 要求按 4 字节传取值，与 size_of::<i32>() 一致。
    let result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE as u32,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
    };
    if result != S_OK {
        // Windows 10（build < 22621）不支持属性 38，或窗口尚未完成初始化：
        // 属预期内的环境差异，记日志后照常返回。
        log::debug!("DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE) failed: {result:#x}");
    }
    // 成败都算「已尝试」：返回 true 让调用方停止重试，避免逐帧刷 dwmapi。
    true
}

unsafe extern "system" fn subclass_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // 托盘 / 热键发来的显隐消息只该由主窗口处理：键盘焦点窗口也挂着
    // 同一个子类钩子，不能让它把隐藏窗口的活干了。
    if is_main_window(hwnd) {
        // 关闭按钮 / Ctrl+W：开启「关闭到托盘」时把窗口藏起来，应用继续在
        // 托盘里跑（路由与全局热键都不中断）。关掉该开关则走框架的正常
        // 关闭流程：窗口销毁 → UI 线程退出 → 整个应用退出。
        if msg == WM_CLOSE && CLOSE_TO_TRAY.load(Ordering::SeqCst) {
            ShowWindow(hwnd, SW_HIDE);
            WANT_VISIBLE.store(false, Ordering::SeqCst);
            return 0;
        }

        // 显示 / 隐藏必须回到窗口所属的线程上做，所以托盘线程只投递消息，
        // 真正的动作在 UI 线程的窗口过程里执行。
        if msg == WM_APP_SHOW {
            show_window_handle(hwnd);
            return 0;
        }
        if msg == WM_APP_HIDE {
            ShowWindow(hwnd, SW_HIDE);
            return 0;
        }

        // 系统深浅色主题切换：Windows 在设置里改主题时广播 WM_SETTINGCHANGE，
        // lParam 是变化区域名。「ImmersiveColorSet」才代表颜色/主题变化，
        // 其它区域（字体、区域设置等）与主题无关，不该触发重绘。
        // 这里只通知，不吞消息：让原始窗口过程照常处理。
        if msg == WM_SETTINGCHANGE {
            if let Some(area) = setting_change_area(lparam) {
                if area.eq_ignore_ascii_case("ImmersiveColorSet") {
                    notify_theme_listener();
                }
            }
        }
    }

    // 快捷键捕获：录制期间拦截所有按键，翻译成 Ctrl+Alt+M 这样的字符串。
    if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
        if let Some(result) = handle_capture_key(wparam as u32) {
            return result;
        }

        // Ctrl+W 关闭窗口。
        //
        // 旧版用的是 reactor 的 `keyboard_accelerator`，但 0.101 的
        // `AcceleratorKey` 只枚举了方向键 / 数字键 / 少量字母，没有 W，
        // 且 `key_accelerators` 只能挂在 Button / Grid 上。因此改在窗口
        // 过程里直接判定，效果等价且不依赖框架的加速键实现。
        if msg == WM_KEYDOWN && wparam as u32 == 'W' as u32 {
            let ctrl_down = unsafe { GetKeyState(VK_CONTROL as i32) < 0 };
            if ctrl_down {
                close_window();
                return 0;
            }
        }

        // Ctrl+, 打开设置页；Esc 从设置页返回。
        //
        // Esc 在这里吞掉是安全的：下拉框 / 弹出层打开时焦点在独立的 popup
        // 窗口上，主窗口收不到该键；热键录制期间的 Esc 也已经在上面的
        // capture 分支处理并返回，轮不到这里。
        if msg == WM_KEYDOWN {
            let key = wparam as u32;
            if key == VK_OEM_COMMA as u32 && unsafe { GetKeyState(VK_CONTROL as i32) < 0 } {
                notify_nav_listener(NavShortcut::OpenSettings);
                return 0;
            }
            if key == VK_ESCAPE as u32 {
                notify_nav_listener(NavShortcut::Back);
                return 0;
            }
        }
    }

    // 录制期间不要让 Alt 打开系统菜单：菜单一旦弹出，紧接着按下的主键
    // 会被菜单吃掉，组合键就再也收不到了。
    if msg == WM_SYSCOMMAND && (wparam & 0xFFF0) == SC_KEYMENU && hotkey_capture_active() {
        return 0;
    }

    // 移动/缩放拖拽结束后保存窗口位置，供下次启动恢复。
    if msg == WM_EXITSIZEMOVE {
        save_window_placement(hwnd);
    }

    // 每个窗口都必须用**自己**的原始窗口过程来派发消息：
    // 共用槽位会把消息派给别的窗口，二次子类化则会把「我们自己」当成原始
    // 过程，造成无限递归 → 栈溢出 → 0xc000041d 崩溃。
    let orig = REGISTRY.lookup(hwnd as usize);
    let result = match orig {
        Some(orig) => unsafe {
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(*mut std::ffi::c_void, u32, usize, isize) -> isize,
                >(orig as isize)),
                hwnd,
                msg,
                wparam,
                lparam,
            )
        },
        // 没有记录到原始窗口过程时不能瞎猜（否则消息会被派发到别的窗口），
        // 交给系统默认处理。
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    };

    // 窗口销毁后不再保留它的槽位。
    if msg == WM_NCDESTROY {
        REGISTRY.forget(hwnd as usize);
    }

    result
}

/// 给窗口装上子类钩子，并记住它自己的原始窗口过程。
///
/// 已经子类化过的窗口直接返回：重复设置会让 `SetWindowLongPtrW` 返回
/// 我们自己刚装上去的过程，原始过程就此丢失。
unsafe fn subclass_window(hwnd: HWND) {
    let addr = hwnd as usize;
    if REGISTRY.slot(addr).is_some() {
        return;
    }
    let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, subclass_wndproc as *const () as isize)
        as *mut c_void;
    if prev.is_null() {
        return;
    }
    if !REGISTRY.record(addr, prev as usize) {
        // 没有空槽位了：撤销子类化，别把窗口过程留成我们的。
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev as isize);
        log::warn!("Subclass table full, window {addr} left untouched");
    }
}

/// 撤销窗口的子类化，把它自己的窗口过程还回去。
unsafe fn restore_subclass(hwnd: usize) {
    let Some(slot) = REGISTRY.slot(hwnd) else {
        return;
    };
    let orig = REGISTRY.origs[slot].load(Ordering::SeqCst);
    // 只有当这个句柄上的窗口过程还是我们装的那个时才还原：
    // 窗口销毁后句柄可能被系统回收给别的窗口，乱改会破坏它。
    let current = GetWindowLongPtrW(hwnd as *mut c_void, GWLP_WNDPROC);
    if orig != 0 && current == subclass_wndproc as *const () as isize {
        SetWindowLongPtrW(hwnd as *mut c_void, GWLP_WNDPROC, orig as isize);
    }
    REGISTRY.forget(hwnd);
}

/// 安装窗口子类钩子：处理「关闭到托盘」和窗口位置记忆。
///
/// WinUI 的窗口标题在首帧渲染之后才设置好，因此首帧往往还找不到窗口。
/// 这里允许重复调用：装好之后立刻返回（只读几个原子变量），
/// 未装好时继续找窗口，直到找到为止。
pub fn install_window_hooks() {
    if MAIN_HOOKED_HWND.load(Ordering::SeqCst) != 0 {
        // 主窗口已经钩好，但键盘焦点可能落在另一个窗口上，
        // 仍然要继续检查。
        subclass_keyboard_focus_window();
        return;
    }

    let Some(hwnd) = find_hwnd() else {
        return;
    };

    unsafe {
        subclass_window(hwnd);
    }
    MAIN_HOOKED_HWND.store(hwnd as usize, Ordering::SeqCst);
    // 窗口刚就绪：按期望状态决定显不显示（「启动时最小化」在这里生效）。
    apply_desired_visibility(hwnd);
    log::info!("Window hooks installed (close-to-tray + placement tracking)");
    subclass_keyboard_focus_window();
}

/// 把「当前键盘焦点所在窗口」也子类化。
///
/// WinUI 3 不会把键盘消息发到主窗口：XAML 内容挂在自己的隐藏窗口上，
/// 键盘焦点落在那个窗口，WM_KEYDOWN 也发给它。主窗口上的子类钩子
/// 因此收不到按键，设置页的快捷键录制必须钩住这个窗口。
///
/// GetFocus 只能在拥有键盘焦点的线程上调用，本函数运行在 UI 线程。
fn subclass_keyboard_focus_window() {
    let focus = unsafe { GetFocus() };
    if focus.is_null() {
        return;
    }
    let Some(hwnd) = find_hwnd() else {
        return;
    };
    if focus == hwnd {
        // 焦点还在主窗口上（主窗口已经钩过）。
        return;
    }
    let focus_addr = focus as usize;
    if KEYBOARD_HWND.load(Ordering::SeqCst) == focus_addr {
        return;
    }

    // 焦点换到了另一个窗口：先把上一个焦点窗口的窗口过程恢复回去。
    // 否则它会继续挂着我们的子类，而槽位里记的又是别的窗口的原始过程，
    // 消息就会被派发到错误的窗口过程上；焦点再切回来时也会变成二次
    // 子类化，把我们自己当成「原始窗口过程」保存下来。
    let previous = KEYBOARD_HWND.swap(focus_addr, Ordering::SeqCst);
    if previous != 0 {
        unsafe {
            restore_subclass(previous);
        }
    }

    unsafe {
        subclass_window(focus);
    }
    log::info!("Keyboard focus window {focus_addr} subclassed for hotkey capture");
}

/// 设置「启动时隐藏窗口」。
///
/// 托盘模式（开机自启、配置里的「启动时最小化」）下窗口压根不会被创建；
/// 这里记录的是「窗口真被创建出来时该是什么状态」。
pub fn set_start_hidden(hidden: bool) {
    WANT_VISIBLE.store(!hidden, Ordering::SeqCst);
}

/// 托盘 / 热键线程调用：显示控制面板窗口。
///
/// 窗口可能还没创建（托盘模式下没起 UI 线程），所以先记下「应当可见」的
/// 意图，再把 UI 线程拉起来；窗口就绪后会按这个意图显示。
pub fn show_window() {
    request_visibility(true);
    crate::ui_host::ensure_ui_thread();
}

/// 托盘菜单调用：显示 / 隐藏控制面板窗口。
pub fn toggle_window_visibility() {
    let next = !WANT_VISIBLE.load(Ordering::SeqCst);
    request_visibility(next);
    if next {
        // 隐藏时不需要窗口存在；要显示时才把 UI 线程拉起来。
        crate::ui_host::ensure_ui_thread();
    }
}

/// 设置窗口的期望可见性，并在窗口已经存在时立刻生效。
fn request_visibility(visible: bool) {
    WANT_VISIBLE.store(visible, Ordering::SeqCst);
    let Some(hwnd) = find_hwnd() else {
        // 窗口还没创建：首帧时按 WANT_VISIBLE 决定显不显示。
        return;
    };
    unsafe {
        // 显示 / 隐藏必须回到窗口所属的线程上做，所以这里只投递消息。
        if visible {
            PostMessageW(hwnd, WM_APP_SHOW, 0, 0);
        } else {
            PostMessageW(hwnd, WM_APP_HIDE, 0, 0);
        }
    }
}

/// 显示窗口，并把它带到前台。
///
/// 窗口处于最小化状态时**必须**用 `SW_RESTORE`，用 `SW_SHOW` 是没用的：
/// `SW_SHOW` 的语义是「按当前大小和位置显示并激活」，而对最小化的窗口来说
/// 「当前状态」就是最小化，调用之后 `IsIconic` 依然为真——窗口根本不会回到
/// 屏幕。这正是「窗口最小化后点托盘图标没反应」的根因（实测：最小化的窗口
/// `ShowWindow(SW_SHOW)` 之后 `IsIconic` 仍为 `true`，只有
/// `ShowWindow(SW_RESTORE)` 才会变成 `false`）。
///
/// `SW_RESTORE` 会还原到最小化**之前**的状态（普通尺寸或最大化），
/// 所以本来就最大化的窗口不会被误还原成普通窗口。
fn show_window_handle(hwnd: HWND) {
    unsafe {
        let minimized = IsIconic(hwnd) != 0;
        ShowWindow(hwnd, if minimized { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 窗口就绪后按期望状态显示或隐藏（UI 线程）。
fn apply_desired_visibility(hwnd: HWND) {
    let want = WANT_VISIBLE.load(Ordering::SeqCst);
    let visible = unsafe { IsWindowVisible(hwnd) != 0 };
    if want == visible {
        return;
    }
    if want {
        show_window_handle(hwnd);
    } else {
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// 设置「关闭到托盘」开关（服务线程从配置里读到后写进来）。
pub fn set_close_to_tray(enabled: bool) {
    CLOSE_TO_TRAY.store(enabled, Ordering::SeqCst);
}

// === 快捷键捕获 ===

/// 开始捕获下一次按键组合（设置页的「录制」按钮）。
///
/// 捕获期间会装一个低级键盘钩子（WH_KEYBOARD_LL），在按键送到窗口之前
/// 就把它拦住，直到用户按下一个合法的组合键或者按 Esc 取消。
pub fn arm_hotkey_capture() {
    CAPTURE_RESULT.lock().take();
    CAPTURE_MODIFIERS.store(0, Ordering::SeqCst);
    HOTKEY_CAPTURE_ARMED.store(true, Ordering::SeqCst);
    install_capture_hook();
    // 兜底：窗口过程里也挂一道，钩子装不上时还能用。
    subclass_keyboard_focus_window();
}

/// 取消捕获（离开设置页时也要调用，避免把后续输入吞掉）。
pub fn cancel_hotkey_capture() {
    HOTKEY_CAPTURE_ARMED.store(false, Ordering::SeqCst);
    CAPTURE_MODIFIERS.store(0, Ordering::SeqCst);
    CAPTURE_RESULT.lock().take();
    uninstall_capture_hook();
}

/// 装上低级键盘钩子（录制期间用来拦截按键）。
fn install_capture_hook() {
    if CAPTURE_HOOK.load(Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), std::ptr::null_mut(), 0);
        if hook.is_null() {
            log::warn!("SetWindowsHookExW(WH_KEYBOARD_LL) failed");
        } else {
            CAPTURE_HOOK.store(hook as usize, Ordering::SeqCst);
            log::info!("Low-level keyboard hook installed for hotkey capture");
        }
    }
}

/// 卸掉低级键盘钩子。
fn uninstall_capture_hook() {
    let hook = CAPTURE_HOOK.swap(0, Ordering::SeqCst);
    if hook != 0 {
        unsafe {
            UnhookWindowsHookEx(hook as HHOOK);
        }
    }
}

/// 低级键盘钩子：在按键被送到窗口之前拦住它。
///
/// 为什么不用窗口过程：WinUI 3 的键盘焦点在一个隐藏窗口上，而且第一次
/// 按 Alt 时系统会进入「菜单激活」状态，紧接着按下的主键会被系统菜单
/// 吃掉，组合键根本收不到。低级钩子发生在消息分发之前，每一个按键都
/// 拿得到，修饰键状态也由自己累计，不依赖 `GetKeyState`。
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let msg = wparam as u32;
    if code == HC_ACTION as i32
        && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN || msg == WM_KEYUP || msg == WM_SYSKEYUP)
    {
        let ks = &*(lparam as *const KBDLLHOOKSTRUCT);
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        // 只有应用在前台时才拦截，避免影响其它程序。
        if is_app_foreground() {
            return handle_capture_event(ks.vkCode, is_down);
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// 处理一次录制期间的按键事件，返回 1 表示把这个按键吞掉。
fn handle_capture_event(vk: u32, is_down: bool) -> LRESULT {
    if !HOTKEY_CAPTURE_ARMED.load(Ordering::SeqCst) {
        return 0;
    }

    // 修饰键：自己累计状态。吞掉它，主键就不会再触发系统菜单。
    if let Some(bit) = app_core::hotkey::modifier_bit(vk) {
        let mut modifiers = CAPTURE_MODIFIERS.load(Ordering::SeqCst);
        if is_down {
            modifiers |= bit;
        } else {
            modifiers &= !bit;
        }
        CAPTURE_MODIFIERS.store(modifiers, Ordering::SeqCst);
        return 1;
    }

    // 主键抬起：忽略。
    if !is_down {
        return 1;
    }

    // Esc 取消录制。
    if vk as u16 == VK_ESCAPE {
        cancel_hotkey_capture();
        notify_capture_listener();
        return 1;
    }

    let modifiers = CAPTURE_MODIFIERS.load(Ordering::SeqCst);
    if modifiers == 0 {
        // 没有修饰键的组合注册不成全局快捷键（Windows 也不接受）。
        *CAPTURE_RESULT.lock() = Some(CaptureResult::NeedsModifier);
        notify_capture_listener();
        return 1;
    }

    // 不认识的按键（媒体键之类）：忽略，继续等待。
    if let Some(hotkey) = app_core::hotkey::describe(vk, modifiers) {
        *CAPTURE_RESULT.lock() = Some(CaptureResult::Captured(hotkey));
        HOTKEY_CAPTURE_ARMED.store(false, Ordering::SeqCst);
        CAPTURE_MODIFIERS.store(0, Ordering::SeqCst);
        uninstall_capture_hook();
        notify_capture_listener();
    }
    1
}

/// 应用窗口当前是否在前台。
fn is_app_foreground() -> bool {
    unsafe {
        let foreground = GetForegroundWindow();
        !foreground.is_null() && find_hwnd().is_some_and(|hwnd| hwnd == foreground)
    }
}

/// 当前是否正在等待用户按下组合键。
pub fn hotkey_capture_active() -> bool {
    HOTKEY_CAPTURE_ARMED.load(Ordering::SeqCst)
}

/// 取走最近一次捕获的结果（取走后清空）。
pub fn take_capture_result() -> Option<CaptureResult> {
    CAPTURE_RESULT.lock().take()
}

/// 注册捕获回调：捕获状态变化时调用，用来请求一次 UI 重绘。
pub fn set_capture_listener(listener: Arc<dyn Fn() + Send + Sync>) {
    *CAPTURE_LISTENER.lock() = Some(listener);
}

/// 注册主题回调：系统深浅色变化时调用，用来请求一次 UI 重绘。
pub fn set_theme_listener(listener: Arc<dyn Fn() + Send + Sync>) {
    *THEME_LISTENER.lock() = Some(listener);
}

/// 注册导航快捷键回调：窗口过程收到 Ctrl+, / Esc 时调用。
///
/// 回调只在 UI 线程上调用，因此不要求 Send + Sync（见 NAV_LISTENER）。
pub fn set_nav_listener(listener: NavListener) {
    NAV_LISTENER.with(|slot| *slot.borrow_mut() = Some(listener));
}

/// 读取 `WM_SETTINGCHANGE` 的 lParam（变化区域名的宽字符串）。
///
/// lParam 可能是 null（有些广播不带区域名），指针也可能指向无效字符串，
/// 因此限制最大读取长度，避免坏指针导致无限读。返回 None 表示没有区域名。
fn setting_change_area(lparam: LPARAM) -> Option<String> {
    if lparam == 0 {
        return None;
    }
    const MAX_LEN: usize = 64;
    let ptr = lparam as *const u16;
    let mut len = 0usize;
    // SAFETY: 系统保证 WM_SETTINGCHANGE 的 lParam 是 null 结尾的宽字符串；
    // 上限 MAX_LEN 兜底，最多读到上限为止。
    while len < MAX_LEN {
        let ch = unsafe { *ptr.add(len) };
        if ch == 0 {
            break;
        }
        len += 1;
    }
    if len == 0 {
        return None;
    }
    // SAFETY: 上面已确认前 len 个 u16 可读（逐字读到 null 或上限）。
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(String::from_utf16_lossy(slice))
}

/// 窗口过程里的按键处理：返回 `Some(0)` 表示这个按键已被吞掉。
fn handle_capture_key(vk: u32) -> Option<LRESULT> {
    if !HOTKEY_CAPTURE_ARMED.load(Ordering::SeqCst) {
        return None;
    }

    // Esc 取消录制。
    if vk as u16 == VK_ESCAPE {
        cancel_hotkey_capture();
        notify_capture_listener();
        return Some(0);
    }

    // 只按了修饰键：继续等用户按下主键。
    //
    // 这里不能把修饰键本身吞掉：吞掉 Alt 之后系统会进入「菜单激活」状态，
    // 紧接着按下的主键（比如 Alt+M）会被系统菜单吃掉，组合键永远收不到。
    // 让修饰键照常走 DefWindowProc，主键仍然由这里拦截。
    if app_core::hotkey::is_modifier_key(vk) {
        return None;
    }

    let modifiers = current_modifiers();
    if modifiers == 0 {
        // 没有修饰键的组合注册不成全局快捷键（Windows 也不接受）。
        *CAPTURE_RESULT.lock() = Some(CaptureResult::NeedsModifier);
        notify_capture_listener();
        return Some(0);
    }

    // 不认识的按键（媒体键之类）返回 None：忽略，继续等待。
    if let Some(hotkey) = app_core::hotkey::describe(vk, modifiers) {
        *CAPTURE_RESULT.lock() = Some(CaptureResult::Captured(hotkey));
        HOTKEY_CAPTURE_ARMED.store(false, Ordering::SeqCst);
        notify_capture_listener();
    }
    Some(0)
}

/// 当前按下的修饰键掩码。
fn current_modifiers() -> u32 {
    let mut modifiers = 0;
    if key_state(VK_CONTROL) {
        modifiers |= app_core::hotkey::MOD_CONTROL;
    }
    if key_state(VK_MENU) {
        modifiers |= app_core::hotkey::MOD_ALT;
    }
    if key_state(VK_SHIFT) {
        modifiers |= app_core::hotkey::MOD_SHIFT;
    }
    if key_state(VK_LWIN) || key_state(VK_RWIN) {
        modifiers |= app_core::hotkey::MOD_WIN;
    }
    modifiers
}

/// 某个键当前是否处于「按下」状态。
///
/// GetKeyState 返回 i16，最高位（0x8000）表示按键当前处于按下状态。
fn key_state(vk: u16) -> bool {
    unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// 通知 UI：捕获状态有变化，需要重绘。
fn notify_capture_listener() {
    let listener = CAPTURE_LISTENER.lock().clone();
    if let Some(listener) = listener {
        listener();
    }
}

/// 通知 UI：系统主题有变化，需要重绘。
fn notify_theme_listener() {
    let listener = THEME_LISTENER.lock().clone();
    if let Some(listener) = listener {
        listener();
    }
}

/// 通知 UI：用户按下了导航快捷键。
///
/// 先取出回调再调用，避免持着 RefCell 借用执行组件代码（回调里可能再次
/// 触发 set_nav_listener 之类的重入）。
fn notify_nav_listener(action: NavShortcut) {
    let listener = NAV_LISTENER.with(|slot| slot.borrow().clone());
    if let Some(listener) = listener {
        listener(action);
    }
}

/// 保存窗口当前的“正常显示”矩形到注册表。
///
/// 窗口最大化时保存的是还原后的尺寸，避免下次启动直接以最大化尺寸打开。
fn save_window_placement(hwnd: HWND) {
    let Some(rect) = current_normal_rect(hwnd) else {
        return;
    };
    if let Err(e) = app_core::window_placement::save_window_placement(rect) {
        log::warn!("Failed to save window placement: {e}");
    }
}

/// 读取窗口当前的“正常显示”矩形。
fn current_normal_rect(hwnd: HWND) -> Option<WindowRect> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
        return None;
    }

    let rc = placement.rcNormalPosition;
    let rect = WindowRect {
        left: rc.left,
        top: rc.top,
        width: rc.right - rc.left,
        height: rc.bottom - rc.top,
        maximized: placement.showCmd == SW_MAXIMIZE as u32,
    };
    rect.is_valid().then_some(rect)
}

/// 启动时要恢复的窗口位置与大小（物理屏幕像素）。
///
/// 必须在**窗口打开之前**读出来，并交给框架的
/// `WindowVisuals::initial_placement`：框架会在窗口第一次显示之前
/// 就把它摆到记忆的位置，窗口一出现就在那里，不会先出现在默认位置、
/// 过一会儿再跳过去。
///
/// 以前的做法是「窗口显示后再用 SetWindowPos 挪过去」，那次挪动要等
/// 下一次重绘才会发生；而 0.101 只在组件状态变化时才重绘，于是挪动
/// 常常要等到下一次状态变化（实测是启动后的更新检查返回）才发生，
/// 窗口会先停在默认位置好几秒。
///
/// 如果保存的位置已经落在虚拟屏幕之外（显示器被拔掉、分辨率变更），
/// 则放弃恢复，避免窗口“消失”在屏幕外。
///
/// 保存的矩形始终是「还原后」的大小：窗口当时是最大化的话，
/// `maximized` 标记为真，框架会先按这个大小还原，再把窗口最大化。
pub fn initial_window_placement() -> Option<WindowPlacement> {
    let rect = app_core::window_placement::load_window_placement()?;
    let (x, y) = clamp_to_virtual_screen(rect)?;
    Some(WindowPlacement {
        x,
        y,
        width: rect.width,
        height: rect.height,
        // 保存的矩形始终是「还原后」的大小，最大化状态单独记一个标记：
        // 框架会用这个大小还原窗口，再按标记把它最大化。
        maximized: rect.maximized,
    })
}

/// 把保存的矩形夹到虚拟屏幕范围内。
///
/// 返回 `None` 表示保存的位置已经完全不可见（应当放弃恢复）。
fn clamp_to_virtual_screen(rect: WindowRect) -> Option<(i32, i32)> {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    if vw <= 0 || vh <= 0 {
        return Some((rect.left, rect.top));
    }

    let intersects = rect.left < vx + vw
        && rect.left + rect.width > vx
        && rect.top < vy + vh
        && rect.top + rect.height > vy;
    if !intersects {
        return None;
    }

    let max_x = (vx + vw - rect.width).max(vx);
    let max_y = (vy + vh - rect.height).max(vy);
    Some((rect.left.clamp(vx, max_x), rect.top.clamp(vy, max_y)))
}

/// 关闭窗口，语义与点击标题栏关闭按钮完全一致。
///
/// 这里投递 `WM_CLOSE` 而不是直接 `DestroyWindow`，是为了让框架走完整的
/// 关闭流程（保存窗口位置等）。窗口关闭即面板进程退出，托盘图标与路由
/// 由常驻服务进程继续承载。
pub fn close_window() {
    let Some(hwnd) = find_hwnd() else {
        log::warn!("Ctrl+W: window handle not found, cannot close");
        return;
    };
    unsafe {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    }
}

/// 窗口隐藏（最小化到托盘）时闪烁任务栏图标，提醒用户有事发生。
///
/// 隐藏状态下界面上的提示条根本看不到，闪烁是唯一可靠的视觉提示。
/// 窗口可见时不闪烁，避免干扰正在使用应用的用户。
pub fn flash_window_if_hidden() {
    let Some(hwnd) = find_hwnd() else {
        return;
    };
    unsafe {
        if IsWindowVisible(hwnd) != 0 {
            return;
        }
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_ALL,
            // 闪烁若干次后自动停止，避免一直闪下去。
            uCount: 6,
            dwTimeout: 0,
        };
        FlashWindowEx(&info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 子类化登记表的核心不变量：同一个窗口的「原始窗口过程」只能有
    /// 一个，而且第一次记录的那个必须一直保留。
    ///
    /// 崩溃（0xc000041d）就是这条不变量被破坏造成的：二次子类化时
    /// SetWindowLongPtrW 返回的是我们自己装上去的过程，被当成原始过程
    /// 保存后，窗口过程会无限递归。
    ///
    /// 每个用例用自己的登记表实例：Rust 的测试默认并行执行，共用全局
    /// 那张表会互相踩（曾经就这么把 CI 跑挂过一次）。
    #[test]
    fn subclass_registry_keeps_first_original() {
        let registry = SubclassRegistry::new();
        let hwnd = 0x1234_5678usize;

        assert!(registry.record(hwnd, 0xAAAA));
        assert_eq!(registry.lookup(hwnd), Some(0xAAAA));

        // 二次记录（错误路径）不能覆盖最初的原始窗口过程
        assert!(registry.record(hwnd, 0xBBBB));
        assert_eq!(registry.lookup(hwnd), Some(0xAAAA));

        registry.forget(hwnd);
        assert_eq!(registry.lookup(hwnd), None);
    }

    /// 最小化的窗口必须能被「显示」操作还原到屏幕。
    ///
    /// 回归用例：托盘「显示」以前用的是 `SW_SHOW`，而 `SW_SHOW` 对最小化的
    /// 窗口无效（`IsIconic` 仍然为真，窗口不会回到屏幕）——这就是「窗口最小化
    /// 后点托盘图标没反应」的根因。现在统一走 `show_window_handle`：最小化时
    /// 改用 `SW_RESTORE`。
    #[test]
    fn show_window_handle_restores_minimized_window() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, RegisterClassW, SW_MINIMIZE, WNDCLASSW,
            WS_OVERLAPPEDWINDOW,
        };

        unsafe extern "system" fn test_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        unsafe {
            let class_name: Vec<u16> = "AudioRouterRestoreTest\0".encode_utf16().collect();
            let instance = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance,
                lpszClassName: class_name.as_ptr(),
                ..std::mem::zeroed()
            };
            // 重复注册会失败，这里只关心第一次。
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                200,
                100,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            );
            assert!(!hwnd.is_null(), "创建测试窗口失败");

            // 第一次 ShowWindow 会采用 STARTUPINFO 里的初始显示状态，参数被忽略；
            // 从第二次起参数才生效，所以先无意义地调用一次。
            ShowWindow(hwnd, SW_SHOW);
            ShowWindow(hwnd, SW_MINIMIZE);
            assert_ne!(IsIconic(hwnd), 0, "窗口应当处于最小化状态");

            show_window_handle(hwnd);
            assert_eq!(IsIconic(hwnd), 0, "显示操作应当把最小化的窗口还原");

            DestroyWindow(hwnd);
        }
    }

    /// backdrop → DWM 系统背景材质的映射必须覆盖全部三个变体。
    ///
    /// 标题栏材质（dwmapi 的 DWMSBT_*）与 WinUI 内容区 backdrop 是两套枚举，
    /// 映射错了标题栏就会和内容区对不上（例如配置 Acrylic 却显示 Mica）。
    #[test]
    fn backdrop_dwm_value_maps_every_variant() {
        use config::config::Backdrop;
        use windows_sys::Win32::Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
        };

        assert_eq!(backdrop_dwm_value(Backdrop::Mica), DWMSBT_MAINWINDOW);
        assert_eq!(backdrop_dwm_value(Backdrop::MicaAlt), DWMSBT_TABBEDWINDOW);
        assert_eq!(
            backdrop_dwm_value(Backdrop::Acrylic),
            DWMSBT_TRANSIENTWINDOW
        );
    }

    /// WM_SETTINGCHANGE 的 lParam 解析：正常区域名读出原字符串，
    /// null 指针与空串都视为「没有区域名」。
    #[test]
    fn setting_change_area_parses_area_name() {
        let buf: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
        assert_eq!(
            setting_change_area(buf.as_ptr() as isize).as_deref(),
            Some("ImmersiveColorSet")
        );

        let empty: Vec<u16> = vec![0];
        assert_eq!(setting_change_area(empty.as_ptr() as isize), None);
        assert_eq!(setting_change_area(0), None);
    }

    /// 不同窗口各自记着自己的原始窗口过程，互不干扰。
    #[test]
    fn subclass_registry_keeps_windows_separate() {
        let registry = SubclassRegistry::new();
        let a = 0xAAAA_0001usize;
        let b = 0xBBBB_0002usize;

        assert!(registry.record(a, 0x1111));
        assert!(registry.record(b, 0x2222));
        assert_eq!(registry.lookup(a), Some(0x1111));
        assert_eq!(registry.lookup(b), Some(0x2222));

        registry.forget(a);
        assert_eq!(registry.lookup(a), None);
        assert_eq!(registry.lookup(b), Some(0x2222));

        registry.forget(b);
    }
}
