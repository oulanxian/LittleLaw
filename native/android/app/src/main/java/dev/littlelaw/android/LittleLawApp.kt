package dev.littlelaw.android

import android.app.Application
import dev.littlelaw.android.core.EngineRepository
import dev.littlelaw.android.remote.RemoteNotifications

class LittleLawApp : Application() {
    lateinit var repository: EngineRepository
        private set

    override fun onCreate() {
        super.onCreate()
        RemoteNotifications.ensureChannels(this)
        repository = EngineRepository(this)
        repository.start()
    }
}
