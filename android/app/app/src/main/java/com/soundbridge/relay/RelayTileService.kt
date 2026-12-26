package com.soundbridge.relay

import android.content.ComponentName
import android.content.Context
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService

/**
 * Android 10 Quick Settings Tile: 1-tap Connect / Disconnect directly from the notification shade.
 */
class RelayTileService : TileService() {

    override fun onStartListening() {
        super.onStartListening()
        syncTileUi()
    }

    override fun onClick() {
        super.onClick()
        if (AudioRelayService.isRunning) {
            AudioRelayService.stop(this)
        } else {
            val prefs = PrefsStore(this)
            if (prefs.isPaired()) {
                AudioRelayService.start(this)
            }
        }
        syncTileUi()
    }

    private fun syncTileUi() {
        val tile = qsTile ?: return
        val prefs = PrefsStore(this)
        if (!prefs.isPaired()) {
            tile.state = Tile.STATE_UNAVAILABLE
            tile.label = "SoundBridge"
            tile.subtitle = "Perlu Pair"
        } else if (AudioRelayService.isRunning) {
            tile.state = Tile.STATE_ACTIVE
            tile.label = "SoundBridge"
            tile.subtitle = "Aktif"
        } else {
            tile.state = Tile.STATE_INACTIVE
            tile.label = "SoundBridge"
            tile.subtitle = "Standby"
        }
        tile.updateTile()
    }

    companion object {
        fun requestTileSync(context: Context) {
            runCatching {
                requestListeningState(
                    context.applicationContext,
                    ComponentName(context.applicationContext, RelayTileService::class.java)
                )
            }
        }
    }
}
