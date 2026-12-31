//! The music or the video that plays, through MPRIS.
use zbus::{zvariant::OwnedValue, Connection};

const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PATH: &str = "/org/mpris/MediaPlayer2";

pub async fn player(method: &str) -> Result<(), String> {
    let say = |e: zbus::Error| format!("Could not reach the player: {e}");
    let bus = Connection::session().await.map_err(say)?;
    let names: Vec<String> = bus
        .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "ListNames", &())
        .await
        .map_err(say)?
        .body()
        .deserialize()
        .map_err(say)?;
    let mut chosen = None;
    for name in names.into_iter().filter(|n| n.starts_with("org.mpris.MediaPlayer2.")) {
        let state = bus.call_method(Some(name.as_str()), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(PLAYER, "PlaybackStatus")).await;
        let state = state.ok().and_then(|m| m.body().deserialize::<OwnedValue>().ok()).and_then(|v| String::try_from(v).ok());
        // The one that plays, or else the first that could.
        let plays = state.as_deref() == Some("Playing");
        if plays || (chosen.is_none() && state.as_deref() == Some("Paused")) {
            chosen = Some(name);
        }
        if plays {
            break;
        }
    }
    let name = chosen.ok_or("No music or video is playing.")?;
    bus.call_method(Some(name.as_str()), PATH, Some(PLAYER), method, &()).await.map(|_| ()).map_err(say)
}
