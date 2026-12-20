//! The file's Windows Shell menu, with the handlers registered for its type.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{OnceLock, mpsc};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_EXTENDEDVERBS, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, SHBindToParent, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::HMENU;
use windows::core::{Interface, PCSTR, PCWSTR};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow, GWLP_HWNDPARENT, GetCursorPos,
    GetForegroundWindow, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

/// Prepare the Shell menu while Download Complete is visible. Slow third-party Shell handlers
/// run before the user clicks, on a worker that takes focus only when the menu opens.
pub struct PreparedFileMenu {
    path: PathBuf,
    sender: std::sync::mpsc::Sender<Request>,
}

impl PreparedFileMenu {
    pub fn start(path: PathBuf) -> Result<Self, String> {
        let (sender, receiver) = std::sync::mpsc::channel::<Request>();
        let prepare = path.clone();
        spawn(move || {
            let mut prepared = Popup::prepare(HWND(null_mut()), &prepare, false).ok();
            loop {
                let request = match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(request) => request,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        dispatch_shell_messages();
                        continue;
                    }
                };
                let owner = request.owner();
                // SAFETY: a plain query for an HWND that may have closed while we prepared.
                if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(owner.0) } == 0 {
                    continue;
                }
                crate::dialogs::file_menu_now(&prepare, false, |path| {
                    let result = if request.extended {
                        Popup::prepare(owner, path, true).and_then(|menu| menu.track(&request))
                    } else {
                        prepared
                            .take()
                            .map(Ok)
                            .unwrap_or_else(|| Popup::prepare(owner, path, false))
                            .and_then(|menu| menu.track(&request))
                    };
                    result.map_err(|error| error.to_string())
                });
                request.ctx.request_repaint();
                prepared = Popup::prepare(HWND(null_mut()), &prepare, false).ok();
            }
        })?;
        Ok(Self { path, sender })
    }

    pub fn matches(&self, path: &Path) -> bool {
        self.path == path
    }

    pub fn show(
        &self,
        title: &str,
        at: Option<egui::Pos2>,
        ctx: egui::Context,
    ) -> Result<(), String> {
        self.sender
            .send(Request::new(title, at, ctx)?)
            .map_err(|error| error.to_string())
    }
}

/// Messages sent to the single persistent warm STA Shell worker.
enum ServiceMsg {
    Prewarm(PathBuf),
    Show {
        path: PathBuf,
        moved_away: bool,
        request: Request,
    },
}

fn service() -> Result<&'static mpsc::Sender<ServiceMsg>, String> {
    static SERVICE: OnceLock<mpsc::Sender<ServiceMsg>> = OnceLock::new();
    if let Some(tx) = SERVICE.get() {
        return Ok(tx);
    }
    let (tx, rx) = mpsc::channel::<ServiceMsg>();
    spawn(move || {
        let mut cached: Option<(PathBuf, Popup)> = None;
        loop {
            let msg = match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    dispatch_shell_messages();
                    continue;
                }
            };
            match msg {
                ServiceMsg::Prewarm(mut path) => {
                    // Coalesce queued prewarm requests so scrolling through a list only prepares the latest item.
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            ServiceMsg::Prewarm(p) => path = p,
                            show @ ServiceMsg::Show { .. } => {
                                handle_show(show, &mut cached);
                                break;
                            }
                        }
                    }
                    if cached.as_ref().is_some_and(|(p, _)| p == &path) {
                        continue;
                    }
                    cached = None;
                    if path.exists()
                        && let Ok(menu) = Popup::prepare(HWND(null_mut()), &path, false)
                    {
                        cached = Some((path, menu));
                    }
                }
                show @ ServiceMsg::Show { .. } => {
                    handle_show(show, &mut cached);
                }
            }
        }
    })?;
    let _ = SERVICE.set(tx);
    Ok(SERVICE.get().expect("service initialized"))
}

fn handle_show(msg: ServiceMsg, cached: &mut Option<(PathBuf, Popup)>) {
    let ServiceMsg::Show {
        path,
        moved_away,
        request,
    } = msg
    else {
        return;
    };
    let owner = request.owner();
    // SAFETY: a plain query for an HWND that may have closed while queued.
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(owner.0) } == 0 {
        return;
    }
    let took_cached =
        if !moved_away && !request.extended && cached.as_ref().is_some_and(|(p, _)| p == &path) {
            cached.take().map(|(_, menu)| menu)
        } else {
            None
        };
    crate::dialogs::file_menu_now(&path, moved_away, |path| {
        let result = if request.extended {
            Popup::prepare(owner, path, true).and_then(|menu| menu.track(&request))
        } else {
            took_cached
                .map(Ok)
                .unwrap_or_else(|| Popup::prepare(owner, path, false))
                .and_then(|menu| menu.track(&request))
        };
        result.map_err(|error| error.to_string())
    });
    request.ctx.request_repaint();
    // Re-prepare in the background so a second open of the same file is instant.
    if !moved_away
        && path.exists()
        && let Ok(menu) = Popup::prepare(HWND(null_mut()), &path, false)
    {
        *cached = Some((path, menu));
    }
}

/// Pre-warm the classic Explorer context menu for `path` on the persistent warm STA worker.
pub fn prewarm_file_menu(path: PathBuf) {
    if let Ok(tx) = service() {
        let _ = tx.send(ServiceMsg::Prewarm(path));
    }
}

/// Show the file's classic Explorer menu using the persistent warm STA Shell apartment so COM and
/// third-party shell extensions stay loaded and pre-warmed menus open instantly.
pub fn show_file_menu(
    title: &str,
    path: PathBuf,
    moved_away: bool,
    at: Option<egui::Pos2>,
    ctx: egui::Context,
) -> Result<(), String> {
    let request = Request::new(title, at, ctx)?;
    service()?
        .send(ServiceMsg::Show {
            path,
            moved_away,
            request,
        })
        .map_err(|error| error.to_string())
}

fn spawn(work: impl FnOnce() + Send + 'static) -> Result<(), String> {
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn OleInitialize(reserved: *mut std::ffi::c_void) -> i32;
        fn OleUninitialize();
    }
    std::thread::Builder::new()
        .name("file context menu".into())
        .spawn(move || {
            // SAFETY: each new worker starts its own OLE apartment for its Shell handlers.
            let ole = unsafe { OleInitialize(null_mut()) } >= 0;
            work();
            if ole {
                // SAFETY: balances successful initialization on this same thread.
                unsafe { OleUninitialize() };
            }
        })
        .map(drop)
        .map_err(|error| error.to_string())
}

fn dispatch_shell_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    // SAFETY: the apartment drains and dispatches its own queued messages.
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct Request {
    owner: usize,
    point: (i32, i32),
    extended: bool,
    caller: u32,
    ctx: egui::Context,
}

impl Request {
    fn new(title: &str, at: Option<egui::Pos2>, ctx: egui::Context) -> Result<Self, String> {
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        let owner = super::find_own_window(title).ok_or("window not found")?;
        let mut point = windows_sys::Win32::Foundation::POINT::default();
        // SAFETY: read the click before passing the request to another thread. The window belongs
        // to this process and may be gone by the time the request is handled.
        Ok(unsafe {
            if let Some(at) = at {
                let scale = ctx.pixels_per_point();
                point.x = (at.x * scale).round() as i32;
                point.y = (at.y * scale).round() as i32;
                windows_sys::Win32::Graphics::Gdi::ClientToScreen(owner, &mut point);
            } else {
                GetCursorPos(&mut point);
            }
            Self {
                owner: owner.expose_provenance(),
                point: (point.x, point.y),
                extended: GetKeyState(VK_SHIFT as i32) < 0,
                caller: GetCurrentThreadId(),
                ctx,
            }
        })
    }

    fn owner(&self) -> HWND {
        HWND(std::ptr::with_exposed_provenance_mut(self.owner))
    }
}

struct ItemId(*mut ITEMIDLIST);

impl Drop for ItemId {
    fn drop(&mut self) {
        // SAFETY: the Shell allocated this item ID for SHParseDisplayName.
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

const FIRST: u32 = 1;
const LAST: u32 = 0x7fff;

struct Popup {
    context: IContextMenu,
    messages: MenuMessages,
    window: HWND,
    menu: HMENU,
}

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: both handles were created on this thread for this menu.
        unsafe {
            DestroyMenu(self.menu.0);
            DestroyWindow(self.window.0);
        }
    }
}

impl Popup {
    fn prepare(owner: HWND, path: &Path, extended: bool) -> windows::core::Result<Self> {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut item = ItemId(null_mut());
        // SAFETY: this worker has a Shell apartment. The path, PIDLs and COM objects
        // outlive all the calls that borrow them.
        let context = unsafe {
            SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut item.0, 0, None)?;
            let mut child = null_mut();
            let folder = SHBindToParent::<IShellFolder>(item.0, Some(&mut child))?;
            folder.GetUIObjectOf::<IContextMenu>(owner, &[child.cast_const()], None)?
        };
        // The hidden popup window belongs to this thread and receives menu messages, while
        // commands such as Properties and Delete use the app window as their owner.
        let class = windows::core::w!("STATIC");
        // SAFETY: The standard window class needs no custom creation data.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                owner.0,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if window.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let popup = Self {
            messages: MenuMessages {
                with_result: context.cast::<IContextMenu3>().ok(),
                without_result: context.cast::<IContextMenu2>().ok(),
            },
            context,
            window: HWND(window),
            // SAFETY: creates a menu owned by this worker.
            menu: HMENU(unsafe { CreatePopupMenu() }),
        };
        if popup.menu.0.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let mut flags = CMF_EXPLORE;
        if extended {
            flags |= CMF_EXTENDEDVERBS;
        }
        // SAFETY: the menu and its extension handlers live in this apartment.
        unsafe {
            popup
                .context
                .QueryContextMenu(popup.menu, 0, FIRST, LAST, flags)
                .ok()?
        };
        Ok(popup)
    }

    fn track(&self, request: &Request) -> windows::core::Result<()> {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        let owner = request.owner();
        let point = POINT {
            x: request.point.0,
            y: request.point.1,
        };
        // SAFETY: the subclass borrows messages only during the menu loop on this thread.
        // Activate the popup owner on this thread so Escape is handled by the menu loop.
        let command = unsafe {
            let data = std::ptr::from_ref(&self.messages).expose_provenance();
            if SetWindowSubclass(self.window.0, Some(menu_messages), 1, data) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            let thread = GetCurrentThreadId();
            let attached = AttachThreadInput(thread, request.caller, 1) != 0;
            SetWindowLongPtrW(self.window.0, GWLP_HWNDPARENT, owner.0 as _);
            ShowWindow(self.window.0, SW_SHOWNOACTIVATE);
            SetForegroundWindow(self.window.0);
            if attached {
                AttachThreadInput(thread, request.caller, 0);
            }
            let command = TrackPopupMenuEx(
                self.menu.0,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                self.window.0,
                null(),
            ) as u32;
            RemoveWindowSubclass(self.window.0, Some(menu_messages), 1);
            PostMessageW(self.window.0, WM_NULL, 0, 0);
            if GetForegroundWindow() == self.window.0 {
                SetForegroundWindow(owner.0);
            }
            ShowWindow(self.window.0, SW_HIDE);
            command
        };
        if (FIRST..=LAST).contains(&command) {
            let invoke = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_PTINVOKE,
                hwnd: owner,
                // The Shell interprets low-valued pointers as command offsets.
                lpVerb: PCSTR(std::ptr::without_provenance((command - FIRST) as usize)),
                nShow: SW_SHOWNORMAL,
                ptInvoke: point,
                ..Default::default()
            };
            // SAFETY: the extended structure has the CommandInfo prefix and reports its size.
            unsafe {
                self.context
                    .InvokeCommand(std::ptr::from_ref(&invoke).cast::<CMINVOKECOMMANDINFO>())?
            };
        }
        Ok(())
    }
}

struct MenuMessages {
    with_result: Option<IContextMenu3>,
    without_result: Option<IContextMenu2>,
}

unsafe extern "system" fn menu_messages(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    if matches!(
        msg,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        // SAFETY: the subclass is installed only while the worker's MenuMessages is alive.
        let handler = unsafe { &*std::ptr::with_exposed_provenance::<MenuMessages>(data) };
        let mut result = windows::Win32::Foundation::LRESULT(0);
        let w = windows::Win32::Foundation::WPARAM(wparam);
        let l = windows::Win32::Foundation::LPARAM(lparam);
        if let Some(menu) = &handler.with_result {
            if unsafe { menu.HandleMenuMsg2(msg, w, l, Some(&mut result)) }.is_ok() {
                return result.0;
            }
        } else if msg != WM_MENUCHAR
            && let Some(menu) = &handler.without_result
            && unsafe { menu.HandleMenuMsg(msg, w, l) }.is_ok()
        {
            return 0;
        }
    }
    // SAFETY: forward any message the Shell didn't handle to the original window procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
