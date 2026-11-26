package app.freedrop.android;

import app.freedrop.android.IClipSink;

/** The service FreeDrop runs through Shizuku (see ClipWatcherService). */
interface IClipWatcher {
    /** Shizuku's reserved transaction for stopping a user service. */
    void destroy() = 16777114;

    /**
     * Start reporting clipboard changes of user `userId` to `sink`, skipping clips labelled
     * `ownLabel`. Returns "" or the reason it could not start.
     */
    String start(IClipSink sink, int userId, String ownLabel) = 1;

    void stop() = 2;
}
