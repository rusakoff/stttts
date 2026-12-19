use rune::Icon;

macro_rules! outline {
    ($name:ident, $($body:literal),+) => {
        pub static $name: Icon = Icon::svg(
            stringify!($name),
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">"#,
                $($body,)+
                "</g></svg>"
            ),
        );
    };
}

outline!(WAVE, r#"<path d="M3 11v2m4-6v10m5-14v18m5-14v10m4-6v2"/>"#);
outline!(
    TRANSCRIBE,
    r#"<path d="M4 8V5a1 1 0 0 1 1-1h3m8 0h3a1 1 0 0 1 1 1v3m0 8v3a1 1 0 0 1-1 1h-3m-8 0H5a1 1 0 0 1-1-1v-3m4-6h8m-8 4h6"/>"#
);
outline!(
    CHAT,
    r#"<path d="M20 6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v14l4-3h10a2 2 0 0 0 2-2z"/>"#
);
outline!(PLUS, r#"<path d="M12 5v14M5 12h14"/>"#);
outline!(
    SIDEBAR,
    r#"<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M9 5v14"/>"#
);
outline!(
    PANEL_BOTTOM,
    r#"<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 13h18"/>"#
);
outline!(CLOSE, r#"<path d="m6 6 12 12M18 6 6 18"/>"#);
outline!(
    SETTINGS,
    r#"<path d="M4 6h7m4 0h5M4 12h3m4 0h9M4 18h10m4 0h2"/><circle cx="13" cy="6" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="16" cy="18" r="2"/>"#
);
outline!(
    MIC,
    r#"<rect x="9" y="3" width="6" height="12" rx="3"/><path d="M5 11v1a7 7 0 0 0 14 0v-1m-7 8v3m-3 0h6"/>"#
);
outline!(
    LISTEN,
    r#"<path d="M4 13v-1a8 8 0 0 1 16 0v1m-16 0h3a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1H6a2 2 0 0 1-2-2zm16 0h-3a1 1 0 0 0-1 1v4a1 1 0 0 0 1 1h1a2 2 0 0 0 2-2z"/>"#
);
outline!(
    SOUND,
    r#"<path d="M4 9h4l5-4v14l-5-4H4zM16 9a4 4 0 0 1 0 6m2-9a8 8 0 0 1 0 12"/>"#
);
outline!(
    MUTE,
    r#"<path d="M4 9h4l5-4v14l-5-4H4zm13 1 4 4m0-4-4 4"/>"#
);
outline!(
    STOP,
    r#"<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor" stroke="none"/>"#
);
outline!(SEND, r#"<path d="M12 20V4m-6 6 6-6 6 6"/>"#);
outline!(DOWN, r#"<path d="M12 4v16m-6-6 6 6 6-6"/>"#);
outline!(BACK, r#"<path d="M20 12H4m6-6-6 6 6 6"/>"#);
outline!(CHEVRON, r#"<path d="m6 9 6 6 6-6"/>"#);
outline!(
    DOWNLOAD,
    r#"<path d="M12 3v12m-5-5 5 5 5-5M4 17v3h16v-3"/>"#
);
outline!(
    PLUG,
    r#"<path d="M9 3v5m6-5v5M7 8h10v3a5 5 0 0 1-10 0zm5 8v5"/>"#
);
outline!(
    CHECK,
    r#"<circle cx="12" cy="12" r="8"/><path d="m8.5 12 2.4 2.5 4.7-5"/>"#
);
outline!(
    ALERT,
    r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5v5.3m0 3.2h.01"/>"#
);
outline!(
    CLOCK,
    r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7v5l3 2"/>"#
);
outline!(
    DOT,
    r#"<circle cx="12" cy="12" r="5" fill="currentColor" stroke="none"/>"#
);
outline!(
    MORE,
    r#"<path d="M5 12h.01m7 0h.01m7 0h.01" stroke-width="3"/>"#
);
outline!(PLAY, r#"<path d="m8 5 12 7-12 7z"/>"#);
outline!(
    COPY,
    r#"<rect x="8" y="8" width="11" height="12" rx="2"/><path d="M15 5a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2"/>"#
);
outline!(
    BOX,
    r#"<path d="m12 3 8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9"/>"#
);
