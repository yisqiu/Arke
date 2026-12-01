//! Windows UI Automation on Arke's own visible top-level windows, including native pickers.
//! Run on the IPC worker so a modal loop or a provider callback can use the UI thread.
use serde_json::{Value, json};
use windows::Win32::{
    Foundation::{HWND, LPARAM},
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
            IUIAutomationInvokePattern, IUIAutomationScrollItemPattern,
            IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
            IUIAutomationValuePattern, UIA_ExpandCollapsePatternId, UIA_InvokePatternId,
            UIA_ScrollItemPatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
            UIA_ValuePatternId,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
        },
    },
};
use windows::core::{BOOL, BSTR};

fn windows() -> Vec<HWND> {
    unsafe extern "system" fn visit(h: HWND, data: LPARAM) -> BOOL {
        let mut pid = 0;
        // SAFETY: h is from EnumWindows and pid is a valid out parameter.
        unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
        // SAFETY: h is the window currently being enumerated.
        if pid == std::process::id() && unsafe { IsWindowVisible(h) }.as_bool() {
            // SAFETY: data is the exclusive Vec pointer passed to EnumWindows below.
            unsafe { &mut *(data.0 as *mut Vec<HWND>) }.push(h);
        }
        BOOL(1)
    }
    let mut out = Vec::new();
    // SAFETY: visit runs synchronously before its exclusive pointer to out expires.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&raw mut out) as isize));
    }
    out
}
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: pairs with successful CoInitializeEx on this worker thread.
        unsafe { CoUninitialize() }
    }
}

fn inspect(e: &IUIAutomationElement, node: &[usize]) -> Value {
    // SAFETY: this element is a live UIA interface in the calling apartment.
    let name = unsafe { e.CurrentName() }.unwrap_or_default().to_string();
    // SAFETY: same live element; the returned BSTR owns its storage.
    let id = unsafe { e.CurrentAutomationId() }
        .unwrap_or_default()
        .to_string();
    // SAFETY: same live element; UIA reports an unavailable provider through HRESULT.
    let kind = unsafe { e.CurrentLocalizedControlType() }
        .unwrap_or_default()
        .to_string();
    // SAFETY: the property getter reads a BOOL on this apartment.
    let enabled = unsafe { e.CurrentIsEnabled() }.is_ok_and(windows_core::BOOL::as_bool);
    json!({
        "node":node, "name":name, "automation_id":id, "kind":kind,
        "enabled":enabled, "identity":[name,id,kind]
    })
}

/// Inspect or operate controls in the current process. Run on a dedicated COM worker.
///
/// # Errors
/// Returns an error when a control has disappeared, changed identity, or does not
/// support the requested UI Automation pattern.
pub fn handle(args: &Value) -> Result<Value, String> {
    // SAFETY: this dedicated worker uses MTA, and Apartment pairs a successful call with teardown.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
    };
    let _apartment = Apartment;
    // SAFETY: the current worker has initialized COM and requests the matching UIA interface.
    let uia: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| e.to_string())?;
    let own = windows();
    let action = args["action"].as_str().unwrap_or("windows");
    if action == "windows" {
        let mut items = Vec::new();
        for hwnd in own {
            let mut class = [0u16; 128];
            // SAFETY: hwnd came from EnumWindows; class is a writable UTF-16 buffer.
            let count = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
            // SAFETY: UIA is valid on this thread and checks the HWND before returning an element.
            if let Ok(root) = unsafe { uia.ElementFromHandle(hwnd) } {
                items.push(json!({
                    "hwnd":hwnd.0 as usize, "class":String::from_utf16_lossy(&class[..count]),
                    "root":inspect(&root,&[])
                }));
            }
        }
        return Ok(json!(items));
    }
    let hwnd = own
        .into_iter()
        .find(|h| Some(h.0 as u64) == args["hwnd"].as_u64())
        .ok_or("Expected an Arke HWND from the windows action")?;
    let mut node = Vec::new();
    if let Some(path) = args["node"].as_array() {
        for part in path {
            let index = part
                .as_u64()
                .filter(|i| *i < 4096)
                .ok_or("Invalid child index")?;
            if node.len() >= 32 {
                return Err("Node path is too deep".into());
            }
            node.push(index as usize);
        }
    }
    // SAFETY: UIA is a live interface owned by this worker.
    let walker = unsafe { uia.ControlViewWalker() }.map_err(|e| e.to_string())?;
    // SAFETY: hwnd was selected from this process and is checked by UIA.
    let mut element = unsafe { uia.ElementFromHandle(hwnd) }.map_err(|e| e.to_string())?;
    for index in &node {
        // SAFETY: both COM interfaces are live in this apartment.
        element = unsafe { walker.GetFirstChildElement(&element) }
            .map_err(|e| format!("Node no longer exists: {e}"))?;
        for _ in 0..*index {
            // SAFETY: both COM interfaces are live in this apartment.
            element = unsafe { walker.GetNextSiblingElement(&element) }
                .map_err(|e| format!("Node no longer exists: {e}"))?;
        }
    }
    let info = inspect(&element, &node);
    if action == "inspect" {
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        // SAFETY: both COM interfaces are live in this apartment.
        let mut child = unsafe { walker.GetFirstChildElement(&element) }.ok();
        let mut list = Vec::new();
        let mut i = 0;
        while let Some(e) = child.take() {
            if i >= offset {
                let mut p = node.clone();
                p.push(i);
                list.push(inspect(&e, &p));
            }
            i += 1;
            // SAFETY: walker and e are live while requesting a sibling.
            child = unsafe { walker.GetNextSiblingElement(&e) }.ok();
            if list.len() == 100 || i >= 4096 {
                break;
            }
        }
        return Ok(
            json!({"element":info,"children":list,"next_offset":if child.is_some()&&i<4096{Some(i)}else{None}}),
        );
    }
    if args["identity"] != info["identity"] {
        return Err(
            "Control changed. Inspect it and pass the returned identity before acting.".into(),
        );
    }
    if !info["enabled"].as_bool().unwrap_or(false) {
        return Err("Control is disabled".into());
    }
    act(action, args, &element)
}

fn act(action: &str, args: &Value, element: &IUIAutomationElement) -> Result<Value, String> {
    macro_rules! perform {
        ($ty:ty,$id:ident,$method:ident $(,$arg:ident)?) => {{
            // SAFETY: UIA checks that the requested typed pattern is supported.
            let pattern=unsafe { element.GetCurrentPatternAs::<$ty>($id) }
                .map_err(|_|"The control does not support this action")?;
            // SAFETY: pattern and any borrowed BSTR remain live through the synchronous call.
            unsafe { pattern.$method($($arg)?) }
        }};
    }
    match action {
        "invoke" => perform!(IUIAutomationInvokePattern, UIA_InvokePatternId, Invoke),
        "set_value" => {
            let text = BSTR::from(args["value"].as_str().ok_or("Missing value")?);
            let text = &text;
            perform!(
                IUIAutomationValuePattern,
                UIA_ValuePatternId,
                SetValue,
                text
            )
        }
        "select" => perform!(
            IUIAutomationSelectionItemPattern,
            UIA_SelectionItemPatternId,
            Select
        ),
        "toggle" => perform!(IUIAutomationTogglePattern, UIA_TogglePatternId, Toggle),
        "expand" => perform!(
            IUIAutomationExpandCollapsePattern,
            UIA_ExpandCollapsePatternId,
            Expand
        ),
        "collapse" => perform!(
            IUIAutomationExpandCollapsePattern,
            UIA_ExpandCollapsePatternId,
            Collapse
        ),
        "scroll_into_view" => perform!(
            IUIAutomationScrollItemPattern,
            UIA_ScrollItemPatternId,
            ScrollIntoView
        ),
        "focus" => {
            // SAFETY: element is live in this apartment; UIA validates the provider.
            unsafe { element.SetFocus() }
        }
        _ => return Err("Unknown accessibility action".into()),
    }
    .map_err(|e| e.to_string())?;
    Ok(json!({"dispatched":true}))
}
