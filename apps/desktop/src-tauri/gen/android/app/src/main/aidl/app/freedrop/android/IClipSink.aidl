package app.freedrop.android;

/** Implemented by the app; called by the privileged clipboard watcher. */
oneway interface IClipSink {
    /** The user copied text (null with sensitive = true: the clip is marked sensitive). */
    void onClip(String text, boolean sensitive);
}
