package dev.littlelaw.android

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import dev.littlelaw.android.ui.LittleLawApp

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val repository = (application as LittleLawApp).repository
        setContent { LittleLawApp(repository) }
    }

    override fun onStart() {
        super.onStart()
        // 回前台:组播锁 + 收割积压事件 + 重扫发现 + 恢复 drain
        // (transport 生命周期见 EngineRepository 类注释)。
        (application as LittleLawApp).repository.onForeground()
    }

    override fun onStop() {
        // 进后台:按后台保活开关决定组播锁/drain 去留。
        (application as LittleLawApp).repository.onBackground()
        super.onStop()
    }
}
