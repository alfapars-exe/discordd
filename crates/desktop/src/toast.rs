//! A Windows notification that does something when it is clicked.
use std::sync::Mutex;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastTemplateType};
use windows_core::{HSTRING, IInspectable, Interface, Ref, Result};

/// The last one: Windows reports a click only while it exists.
static SHOWN: Mutex<Option<ToastNotification>> = Mutex::new(None);

/// `app_id` is the one of the Start menu entry, which gives name and icon.
pub fn show(
    app_id: &str,
    title: &str,
    text: &str,
    clicked: impl Fn() + Send + 'static,
) -> Result<()> {
    let clicked = Mutex::new(clicked);
    let xml = content(title, text)?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    toast.Activated(&TypedEventHandler::new(
        move |_: Ref<ToastNotification>, _: Ref<IInspectable>| {
            if let Ok(clicked) = clicked.lock() {
                clicked();
            }
            Ok(())
        },
    ))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&toast)?;
    if let Ok(mut shown) = SHOWN.lock() {
        *shown = Some(toast);
    }
    Ok(())
}

fn content(title: &str, text: &str) -> Result<XmlDocument> {
    let xml = ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)?;
    let lines = xml.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, line) in [title, text].into_iter().enumerate() {
        let node = xml.CreateTextNode(&HSTRING::from(line))?;
        lines
            .Item(u32::try_from(index).unwrap_or(0))?
            .AppendChild(&node.cast::<windows::Data::Xml::Dom::IXmlNode>()?)?;
    }
    Ok(xml)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_is_text() {
        let xml = content("HiChat! — Güncelleme", "<v3> & more").expect("xml");
        let xml = xml.GetXml().expect("text").to_string();
        assert!(
            xml.contains("Güncelleme") && xml.contains("&lt;v3&gt; &amp; more"),
            "{xml}"
        );
    }
}
