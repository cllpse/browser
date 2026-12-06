//! Which tabs are playing sound, for the speaker on inactive tabs.
//!
//! CEF doesn't say whether a browser is audible, as Chrome's tab strip
//! knows (its `CefAudioHandler` takes the sound over and mutes it). So a
//! script in every frame watches what can make sound and reports through
//! the console, as the ad blocker's does:
//!
//! - Media elements (`<video>`, `<audio>`, `new Audio()`): playing, not
//!   muted, volume above zero, and decoding audio (a video without sound
//!   decodes none). For a stream (`srcObject`, as in calls): one with a live
//!   audio track.
//! - Web Audio: what's connected to a context's speakers is also fed to an
//!   analyser, and counts while its output isn't silent. A context that's
//!   merely running (chat apps keep one for notification sounds) doesn't.
//!
//! A frame reports right away when it starts making sound, and after
//! [`LINGER`] of silence when it stops, so the speaker doesn't flicker
//! between sounds (Chrome waits about as long). A tab is audible while any
//! of its frames is. A frame that loads a new document starts silent.

use cef::*;
use std::collections::HashSet;

/// Starts the page script's messages on the console.
const MARKER: &str = "\u{1}browser-audio:";

/// How long a frame stays audible after its sound stops, in milliseconds.
const LINGER: u32 = 1500;

/// Installed once per document: `(marker, frame, linger)`.
const PAGE_SCRIPT: &str = r#"(marker, frame, linger) => {
  const key = Symbol.for(marker);
  if (window[key]) return;
  window[key] = true;
  const send = console.debug.bind(console);
  const media = new Set();
  const analysers = new Map();
  let reported = false, quietSince = 0, timer = 0;

  const hasAudio = (m) => m.srcObject
    ? (m.srcObject.getAudioTracks?.() ?? []).some((t) => t.enabled && t.readyState === 'live')
    : m.webkitAudioDecodedByteCount > 0;
  const playing = (m) => !m.paused && !m.ended && !m.muted && m.volume > 0;
  const loud = (context, analyser) => {
    if (context.state !== 'running') return false;
    const samples = new Float32Array(analyser.fftSize);
    analyser.getFloatTimeDomainData(samples);
    return samples.some((s) => Math.abs(s) > 1e-4);
  };

  const check = () => {
    timer = 0;
    let audible = false, busy = false;
    for (const m of media) {
      if (m.paused || m.ended) { if (!m.isConnected) media.delete(m); continue; }
      busy = true;
      if (playing(m) && hasAudio(m)) audible = true;
    }
    for (const [context, analyser] of analysers) {
      if (context.state === 'closed') { analysers.delete(context); continue; }
      if (context.state === 'running') busy = true;
      if (loud(context, analyser)) audible = true;
    }
    const now = performance.now();
    if (audible) quietSince = 0;
    else if (reported && !quietSince) quietSince = now;
    const report = audible || (reported && now - quietSince < linger);
    if (report !== reported) {
      reported = report;
      send(marker + JSON.stringify({ frame, audible: report }));
    }
    // Keep looking while something plays or the speaker lingers: audio is
    // decoded, and Web Audio heard, only after playing starts.
    if (busy || reported) timer = setTimeout(check, 500);
  };
  const soon = () => { if (!timer) timer = setTimeout(check, 50); };

  // Elements in the document, as their events pass by.
  const watch = (event) => {
    if (event.target instanceof HTMLMediaElement) { media.add(event.target); soon(); }
  };
  for (const type of ['play', 'playing', 'pause', 'ended', 'volumechange', 'emptied']) {
    document.addEventListener(type, watch, true);
  }
  // Elements that never join it (new Audio()).
  const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function (...args) {
    media.add(this);
    soon();
    return play.apply(this, args);
  };
  // What's connected to a context's speakers.
  const Node = window.AudioNode?.prototype;
  if (Node) {
    const connect = Node.connect;
    Node.connect = function (target, ...rest) {
      const result = connect.call(this, target, ...rest);
      try {
        const context = this.context;
        if (target instanceof AudioDestinationNode && !(context instanceof OfflineAudioContext)) {
          let analyser = analysers.get(context);
          if (!analyser) {
            analyser = context.createAnalyser();
            analysers.set(context, analyser);
            context.addEventListener('statechange', soon);
          }
          connect.call(this, analyser);
          soon();
        }
      } catch {}
      return result;
    };
  }
  addEventListener('pagehide', () => {
    if (reported) send(marker + JSON.stringify({ frame, audible: false }));
    reported = false;
  });
}"#;

/// Starts watching for sound in the document `frame` started loading.
/// Call from `on_load_start`.
pub fn on_load_start(frame: &mut Frame) {
    let url = CefString::from(&frame.url()).to_string();
    if !(url.starts_with("http:") || url.starts_with("https:") || url.starts_with("file:")) {
        return;
    }
    let script = format!(
        "({PAGE_SCRIPT})({}, {}, {LINGER});",
        json(MARKER),
        json(CefString::from(&frame.identifier()).to_string()),
    );
    frame.execute_java_script(Some(&script.as_str().into()), Some(&url.as_str().into()), 0);
}

/// A frame's report, if `message` is one: the frame, and whether it's
/// audible.
pub fn report(message: &str) -> Option<(String, bool)> {
    let report: serde_json::Value = serde_json::from_str(message.strip_prefix(MARKER)?).ok()?;
    Some((report["frame"].as_str()?.to_string(), report["audible"].as_bool()?))
}

/// The frames of one browser that are making sound.
#[derive(Default)]
pub struct Audible(HashSet<String>);

impl Audible {
    /// Notes a frame's report.
    pub fn set(&mut self, frame: String, audible: bool) {
        if audible {
            self.0.insert(frame);
        } else {
            self.0.remove(&frame);
        }
    }

    /// `frame` loads a new document: silent until it says otherwise. A main
    /// frame's new document replaces its subframes too.
    pub fn loading(&mut self, frame: &str, main: bool) {
        if main {
            self.0.clear();
        } else {
            self.0.remove(frame);
        }
    }

    pub fn any(&self) -> bool {
        !self.0.is_empty()
    }
}

fn json(value: impl serde::Serialize) -> String {
    serde_json::to_string(&value).unwrap_or_else(|_| "null".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_reports() {
        let message = format!("{MARKER}{{\"frame\":\"7-ABC\",\"audible\":true}}");
        assert_eq!(report(&message), Some(("7-ABC".into(), true)));
        assert_eq!(report("hello"), None);
        assert_eq!(report(&format!("{MARKER}nonsense")), None);
    }

    #[test]
    fn a_tab_is_audible_while_any_frame_is() {
        let mut audible = Audible::default();
        audible.set("sub".into(), true);
        audible.set("main".into(), true);
        audible.set("main".into(), false);
        assert!(audible.any());
        audible.loading("sub", false);
        assert!(!audible.any());
        audible.set("sub".into(), true);
        audible.loading("main", true);
        assert!(!audible.any());
    }
}
