use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use futures::stream::select;
use futures_util::TryStreamExt;
use serde::Deserialize;
use std::ops::Add;
use std::process::Command;
use zbus::{
    fdo::DBusProxy,
    zvariant::{self},
    Connection, MatchRule, MessageStream,
};

#[derive(Deserialize)]
#[serde(default)]
struct Config {
    dark_profile: String,
    default_profile: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            dark_profile: "dark".to_string(),
            default_profile: "default".to_string(),
        }
    }
}

fn find_config() -> Option<PathBuf> {
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").expect("HOME not set")).join(".config")
        });

    let candidate = config_home.join("lights-out.conf");
    if candidate.exists() {
        return Some(candidate);
    }

    let config_dirs = std::env::var("XDG_CONFIG_DIRS")
        .unwrap_or_else(|_| "/etc/xdg".to_string());

    for dir in config_dirs.split(':').filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(dir).join("lights-out.conf");
        if candidate.exists() {
            return Some(candidate);
        }
    }

    None
}

fn load_config() -> Result<Config, Box<dyn std::error::Error>> {
    match find_config() {
        Some(path) => {
            println!("Loading config from {}", path.display());
            let text = std::fs::read_to_string(&path)?;
            Ok(yaml_serde::from_str(&text)?)
        }

        None => Ok(Config::default()),
    }
}

trait Action {
    fn fullscreen(&self);
    fn windowed(&self);
}

struct OpenRGBAction {
    default: String,
    dark: String,
}

impl Action for OpenRGBAction {
    fn fullscreen(&self) {
        if let Err(x) = Command::new("openrgb").args(["--profile", &self.dark]).status() {
            println!("Setting OpenRGB fullscreen profile failed: {}", x);
        }
    }

    fn windowed(&self) {
        if let Err(x) = Command::new("openrgb").args(["--profile", &self.default]).status() {
            println!("Setting OpenRGB windowed profile failed: {}", x);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Transition {
    None,
    Fullscreen,
    Windowed,
}

impl Add for Transition {
    type Output = Transition;

    fn add(self, t2: Transition) -> Transition {
        match (self, t2) {
            (Transition::Windowed, Transition::Fullscreen) => Transition::None,
            (Transition::Fullscreen, Transition::Windowed) => Transition::None,
            (Transition::None, r) => r,
            (r, _) => r,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    locks: HashSet<String>,
    mpv_names: HashSet<String>,
}

impl State {
    fn add(&mut self, obj: &str) -> Transition {
        let was_empty = self.locks.is_empty();
        self.locks.insert(obj.to_string());

        if was_empty {
            Transition::Fullscreen
        } else {
            Transition::None
        }
    }

    fn remove(&mut self, obj: &str) -> Transition {
        let was_non_empty = !self.locks.is_empty();
        self.locks.remove(obj);

        if was_non_empty && self.locks.is_empty() {
            Transition::Windowed
        } else {
            Transition::None
        }
    }
}

fn process_field(
    entry: (&zvariant::Value, &zvariant::Value),
    sender: String,
    state: &mut State,
) -> Transition {
    if let (zvariant::Value::Str(key), zvariant::Value::Value(zvalue)) = entry {
        return match key.as_str() {
            "Fullscreen" => {
                if let zvariant::Value::Bool(true) = **zvalue {
                    state.add(&sender)
                } else if let zvariant::Value::Bool(false) = **zvalue {
                    state.remove(&sender)
                } else {
                    Transition::None
                }
            }

            "CanSetFullscreen" => {
                if let zvariant::Value::Bool(false) = **zvalue {
                    state.remove(&sender)
                } else {
                    Transition::None
                }
            }

            _ => Transition::None,
        };
    }

    Transition::None
}

async fn properties_changed(
    msg: &zbus::Message,
    body: &zbus::zvariant::Structure<'_>,
    state: &mut State,
) -> Vec<Transition> {
    let sender = msg.header().sender().unwrap().to_string();

    if !state.mpv_names.contains(&sender) {
        return vec![];
    }

    let mut result = Vec::<Transition>::new();

    for field in body.fields() {
        if let zvariant::Value::Dict(dict) = field {
            result.extend(
                dict.iter().map(|entry| process_field(entry, sender.clone(), state)),
            );
        }
    }

    result
}

async fn name_owner_changed(
    _msg: &zbus::Message,
    body: &zbus::zvariant::Structure<'_>,
    state: &mut State,
) -> Vec<Transition> {
    let mut result = Vec::<Transition>::new();

    if let [zvariant::Value::Str(name), zvariant::Value::Str(old_owner), zvariant::Value::Str(new_owner)] = body.fields() {
        if name.starts_with("org.mpris.MediaPlayer2.mpv") {
            // An mpv instance acquired this well-known name.
            if !new_owner.is_empty() {
                state.mpv_names.insert(new_owner.to_string());
            }

            // An mpv instance released this well-known name.
            if !old_owner.is_empty() && new_owner.is_empty() {
                state.mpv_names.remove(old_owner.as_str());
                result.push(state.remove(old_owner.as_str()));
            }
        } else if new_owner.is_empty() && state.mpv_names.remove(old_owner.as_str()) {
            // A tracked unique name disappeared without a preceding
            // well-known-name change.
            result.push(state.remove(old_owner.as_str()));
        }
    }

    result
}

async fn monitor(conn: &Connection, actions: &Vec<Box<dyn Action>>) -> zbus::Result<()> {
    let rule_mpris = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus.Properties")?
        .member("PropertiesChanged")?
        .path("/org/mpris/MediaPlayer2")?
        .build();

    let stream_mpris = MessageStream::for_match_rule(rule_mpris, conn, None).await?;

    let rule_name = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .build();

    let stream_name = MessageStream::for_match_rule(rule_name, conn, None).await?;

    let mut stream = select(stream_name, stream_mpris);
    let mut state = State::default();

    // Discover mpv instances already running before we started.
    // Streams are set up first so we can't miss a concurrent start.
    let dbus = DBusProxy::new(conn).await?;
    for name in dbus.list_names().await? {
        if name.starts_with("org.mpris.MediaPlayer2.mpv") {
            if let Ok(owner) = dbus.get_name_owner(name.into()).await {
                state.mpv_names.insert(owner.to_string());
            }
        }
    }

    while let Some(msg) = stream.try_next().await? {
        let body = msg.body();
        let body: zbus::zvariant::Structure = body.deserialize()?;
        let member = msg.header().member().unwrap().to_string();

        let ts: Vec<Transition> = match member.as_str() {
            "NameOwnerChanged" => name_owner_changed(&msg, &body, &mut state).await,
            "PropertiesChanged" => properties_changed(&msg, &body, &mut state).await,
            _ => vec![],
        };

        let t = ts
            .into_iter()
            .filter(|t| *t != Transition::None)
            .reduce(|a, b| a + b);

        match t {
            Some(Transition::Fullscreen) => actions.iter().for_each(|a| a.fullscreen()),
            Some(Transition::Windowed) => actions.iter().for_each(|a| a.windowed()),
            _ => (),
        }
    }

    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = load_config()?;

    let actions: Vec<Box<dyn Action>> = vec![Box::new(OpenRGBAction {
        default: config.default_profile,
        dark: config.dark_profile,
    })];

    let mut delay = Duration::from_secs(1);

    loop {
        let conn = match Connection::session().await {
            Ok(c) => {
                delay = Duration::from_secs(1);
                c
            }
            Err(e) => {
                eprintln!("D-Bus connection failed: {e}");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
                continue;
            }
        };

        match monitor(&conn, &actions).await {
            Ok(()) => break,
            Err(e) => eprintln!("D-Bus error: {e}"),
        }

        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }

    Ok(())
}
