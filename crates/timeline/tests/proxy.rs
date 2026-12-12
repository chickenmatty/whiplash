//! Proxy metadata on media items.

mod common;
use ::timeline::*;
use common::*;
use std::path::PathBuf;

fn proxy(w: u32, h: u32) -> Proxy {
    Proxy { path: PathBuf::from(format!("/m/Proxies/a_{w}x{h}.mov")), width: w, height: h }
}

#[test]
fn sizes() {
    assert_eq!(ProxySize::Scale(0.5).dimensions(3840, 2160), Some((1920, 1080)));
    assert_eq!(ProxySize::Scale(0.75).dimensions(3840, 2160), Some((2880, 1620)));
    assert_eq!(ProxySize::Scale(0.25).dimensions(3840, 2160), Some((960, 540)));
    assert_eq!(ProxySize::Height(540).dimensions(3840, 2160), Some((960, 540)));
    // Odd results are rounded to even numbers.
    assert_eq!(ProxySize::Scale(0.5).dimensions(1918, 1078), Some((960, 540)));
    // Never upscale, never below 16 px.
    assert_eq!(ProxySize::Height(4000).dimensions(1280, 720), Some((1280, 720)));
    assert_eq!(ProxySize::Scale(0.001).dimensions(1280, 720), Some((16, 16)));
    for bad in [ProxySize::Scale(0.0), ProxySize::Scale(-1.0), ProxySize::Scale(f64::NAN), ProxySize::Height(0)] {
        assert_eq!(bad.dimensions(1920, 1080), None);
    }
    assert_eq!(ProxySize::Scale(0.5).dimensions(0, 0), None);
}

#[test]
fn attach_detach_and_undo() {
    let mut tl = Timeline::default();
    let v = tl.add_media(video_av(10.0));
    let mut ed = Editor::new(tl);
    ed.apply(&Command::SetMediaProxy { media: v, proxy: Some(proxy(960, 540)) }).unwrap();
    assert_eq!(ed.timeline().media(v).unwrap().proxy, Some(proxy(960, 540)));
    ed.apply(&Command::SetMediaProxy { media: v, proxy: None }).unwrap();
    assert_eq!(ed.timeline().media(v).unwrap().proxy, None);
    assert!(ed.undo());
    assert_eq!(ed.timeline().media(v).unwrap().proxy, Some(proxy(960, 540)));
}

#[test]
fn rejects_non_video_and_unknown_media() {
    let mut tl = Timeline::default();
    let a = tl.add_media(audio(4.0));
    let i = tl.add_media(png_alpha());
    let before = tl.clone();
    for m in [a, i] {
        assert!(Command::SetMediaProxy { media: m, proxy: Some(proxy(10, 10)) }.apply_to(&mut tl).is_err());
    }
    assert_eq!(
        Command::SetMediaProxy { media: MediaId(999), proxy: None }.apply_to(&mut tl),
        Err(EditError::MediaNotFound(MediaId(999)))
    );
    let v = tl.add_media(video_only(2.0));
    let before_v = tl.clone();
    assert!(Command::SetMediaProxy { media: v, proxy: Some(proxy(0, 540)) }.apply_to(&mut tl).is_err());
    assert_eq!(tl, before_v);
    assert_ne!(before, tl); // only the add_media changed it
}

#[test]
fn json_shapes_and_old_projects() {
    let cmd: Command = serde_json::from_str(
        r#"{"op":"set_media_proxy","media":3,"proxy":{"path":"/p.mov","width":960,"height":540}}"#,
    )
    .unwrap();
    assert!(matches!(cmd, Command::SetMediaProxy { media: MediaId(3), proxy: Some(_) }));
    let req: Request = serde_json::from_str(r#"{"req":"generate_proxies","size":{"scale":0.5}}"#).unwrap();
    assert_eq!(req, Request::GenerateProxies { size: ProxySize::Scale(0.5), media: None, force: false });
    let req: Request = serde_json::from_str(r#"{"req":"generate_proxies","size":{"height":540},"media":[1,2]}"#).unwrap();
    assert_eq!(req, Request::GenerateProxies { size: ProxySize::Height(540), media: Some(vec![MediaId(1), MediaId(2)]), force: false });
    let req: Request = serde_json::from_str(r#"{"req":"generate_proxies","size":{"scale":0.25},"force":true}"#).unwrap();
    assert_eq!(req, Request::GenerateProxies { size: ProxySize::Scale(0.25), media: None, force: true });
    // Job status from an older app (no created/skipped) still parses.
    let st: ::timeline::protocol::ProxyJobStatus =
        serde_json::from_str(r#"{"done":1,"total":3,"current":null,"progress":0.5}"#).unwrap();
    assert_eq!((st.created, st.skipped), (0, 0));

    // Media without a proxy serializes without the field and old files load.
    let mut tl = Timeline::default();
    tl.add_media(video_av(1.0));
    let json = serde_json::to_string(&tl).unwrap();
    assert!(!json.contains("proxy"));
    let back = Editor::from_json(&json).unwrap();
    assert_eq!(back.timeline().media[0].proxy, None);
}

#[test]
fn use_proxies_toggle_keeps_proxies_attached() {
    let mut f = fx(1);
    f.tl.set_media_proxy(f.av, Some(proxy(960, 540))).unwrap();
    assert!(f.tl.use_proxies, "on by default");
    let mut ed = Editor::new(f.tl.clone());
    ed.apply(&Command::SetUseProxies { enabled: false }).unwrap();
    let tl = ed.timeline();
    assert!(!tl.use_proxies);
    assert_eq!(tl.media(f.av).unwrap().proxy, Some(proxy(960, 540)), "proxy stays attached");
    tl.validate().unwrap();
    // One undo step; turning it off twice changes nothing more.
    let rev = ed.revision();
    ed.apply(&Command::SetUseProxies { enabled: false }).unwrap();
    assert_eq!(ed.revision(), rev);
    assert!(ed.undo());
    assert!(ed.timeline().use_proxies);
}

#[test]
fn use_proxies_json() {
    let c: Command = serde_json::from_value(serde_json::json!({"op":"set_use_proxies","enabled":false})).unwrap();
    assert_eq!(c, Command::SetUseProxies { enabled: false });
    // On is the default and isn't written; old projects load with it on.
    let mut tl = fx(1).tl;
    let v = serde_json::to_value(&tl).unwrap();
    assert!(v.get("use_proxies").is_none());
    let back: Timeline = serde_json::from_value(v).unwrap();
    assert!(back.use_proxies);
    tl.set_use_proxies(false);
    let v = serde_json::to_value(&tl).unwrap();
    assert_eq!(v["use_proxies"], serde_json::json!(false));
    assert!(!serde_json::from_value::<Timeline>(v).unwrap().use_proxies);
}
