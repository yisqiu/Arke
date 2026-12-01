//! Windows UI Automation on Arke's own visible top-level windows, including native pickers.
//! Run on the IPC worker so a modal loop or a provider callback can use the UI thread.
use serde_json::{Value, json};
use windows::Win32::{
    Foundation::{HWND, LPARAM},
    System::Com::*,
    UI::{Accessibility::*, WindowsAndMessaging::*},
};
use windows::core::{BOOL, BSTR};

fn windows() -> Vec<HWND> {
    unsafe extern "system" fn visit(h: HWND, data: LPARAM) -> BOOL {
        let mut pid = 0;
        // EnumWindows supplies a live HWND; data points to the Vec for this synchronous call.
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(h).as_bool() {
                (*(data.0 as *mut Vec<HWND>)).push(h);
            }
        }
        BOOL(1)
    }
    let mut out = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&raw mut out) as isize));
    }
    out
}
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn inspect(e: &IUIAutomationElement, node: &[usize]) -> Value {
    unsafe {
        let name = e.CurrentName().unwrap_or_default().to_string();
        let id = e.CurrentAutomationId().unwrap_or_default().to_string();
        let kind = e
            .CurrentLocalizedControlType()
            .unwrap_or_default()
            .to_string();
        json!({"node":node,"name":name,"automation_id":id,"kind":kind,"enabled":e.CurrentIsEnabled().is_ok_and(|v|v.as_bool()),"identity":[name,id,kind]})
    }
}
/// Inspect or operate controls in the current process. Run on a dedicated COM worker.
///
/// # Errors
/// Returns an error when a control has disappeared, changed identity, or does not
/// support the requested UI Automation pattern.
pub fn handle(args: &Value) -> Result<Value, String> {
    // All COM objects are used and released on this worker before its apartment is released.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?
    };
    let _apartment = Apartment;
    let uia: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| e.to_string())?;
    let own = windows();
    let action = args["action"].as_str().unwrap_or("windows");
    if action == "windows" {
        let items=own.iter().filter_map(|h|{
            let mut class=[0u16;128];
            let n=unsafe{GetClassNameW(*h,&mut class)} as usize;
            let root=unsafe{uia.ElementFromHandle(*h)}.ok()?;
            Some(json!({"hwnd":h.0 as usize,"class":String::from_utf16_lossy(&class[..n]),"root":inspect(&root,&[])}))
        }).collect::<Vec<_>>();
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
    let walker = unsafe { uia.ControlViewWalker() }.map_err(|e| e.to_string())?;
    let mut element = unsafe { uia.ElementFromHandle(hwnd) }.map_err(|e| e.to_string())?;
    for index in &node {
        element = unsafe { walker.GetFirstChildElement(&element) }
            .map_err(|_| "Node no longer exists")?;
        for _ in 0..*index {
            element = unsafe { walker.GetNextSiblingElement(&element) }
                .map_err(|_| "Node no longer exists")?;
        }
    }
    let info = inspect(&element, &node);
    if action == "inspect" {
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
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
    unsafe {
        macro_rules! pattern {
            ($ty:ty,$id:ident) => {
                element
                    .GetCurrentPatternAs::<$ty>($id)
                    .map_err(|_| "The control does not support this action")?
            };
        }
        match action {
            "invoke" => pattern!(IUIAutomationInvokePattern, UIA_InvokePatternId).Invoke(),
            "set_value" => pattern!(IUIAutomationValuePattern, UIA_ValuePatternId)
                .SetValue(&BSTR::from(args["value"].as_str().ok_or("Missing value")?)),
            "select" => pattern!(
                IUIAutomationSelectionItemPattern,
                UIA_SelectionItemPatternId
            )
            .Select(),
            "toggle" => pattern!(IUIAutomationTogglePattern, UIA_TogglePatternId).Toggle(),
            "expand" => pattern!(
                IUIAutomationExpandCollapsePattern,
                UIA_ExpandCollapsePatternId
            )
            .Expand(),
            "collapse" => pattern!(
                IUIAutomationExpandCollapsePattern,
                UIA_ExpandCollapsePatternId
            )
            .Collapse(),
            "scroll_into_view" => {
                pattern!(IUIAutomationScrollItemPattern, UIA_ScrollItemPatternId).ScrollIntoView()
            }
            "focus" => element.SetFocus(),
            _ => return Err("Unknown accessibility action".into()),
        }
        .map_err(|e| e.to_string())?
    }
    Ok(json!({"dispatched":true}))
}
