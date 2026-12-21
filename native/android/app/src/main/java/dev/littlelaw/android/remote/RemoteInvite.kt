package dev.littlelaw.android.remote

/**
 * 远控双模式(纯逻辑,无 Android 依赖,可单测):
 *
 * - 请求控制:本机向对方发 remote.request,请求操作对方屏幕,
 *   对方授权(remote.respond)后本机是主控(controller)。
 * - 邀请控制:本机分享自己的屏幕、邀请对方操作。内核线协议
 *   (remote.rs RemoteMessage)只有 Request/Accept/Reject/End/
 *   Input/KeepAlive,没有「邀请对方来控制我」的消息类型,因此
 *   邀请模式不伪造新信令:本机先按用户确认的权限预授权
 *   (armed,限时、只认被邀请的那台已配对设备),再经现有
 *   端到端加密消息通道通知对方;对方点「请求控制」发来
 *   remote.request 后,本机按预授权自动 remote.respond 接受,
 *   会话建立全程仍走现有 remote 信令,本机是被控(host)。
 *   屏幕共享仍需本机在被控界面经系统弹窗授权,不因预授权
 *   跳过系统授权。
 */
data class RemoteInvite(
    val peerId: String,
    val peerName: String,
    /** 预授权范围:查看屏幕恒开,以下三项用户确认时勾选。 */
    val grantInput: Boolean,
    val grantClipboard: Boolean,
    val grantFile: Boolean,
    val expiresAtMs: Long,
) {
    fun isExpired(nowMs: Long): Boolean = nowMs >= expiresAtMs

    fun remainingMs(nowMs: Long): Long =
        (expiresAtMs - nowMs).coerceAtLeast(0)

    /**
     * 对方 remote.request 到达时是否按预授权自动接受:
     * 只认被邀请设备、未过期;返回实际授予权限
     * (预授权与对方申请取交集,requestedKnown=false 时按
     * 预授权),不匹配/已过期返回 null(走正常授权弹窗)。
     */
    fun autoGrant(
        fromPeerId: String,
        nowMs: Long,
        requestedKnown: Boolean,
        requestedInput: Boolean,
        requestedClipboard: Boolean,
        requestedFile: Boolean,
    ): Grant? {
        if (fromPeerId != peerId || isExpired(nowMs)) return null
        return Grant(
            input = grantInput && (!requestedKnown || requestedInput),
            clipboard = grantClipboard &&
                (!requestedKnown || requestedClipboard),
            file = grantFile && (!requestedKnown || requestedFile),
        )
    }

    data class Grant(
        val input: Boolean,
        val clipboard: Boolean,
        val file: Boolean,
    )

    /** 预授权权限文案(邀请通知与本机等待状态共用)。 */
    fun grantText(): String = buildList {
        add("查看屏幕")
        if (grantInput) add("操作")
        if (grantClipboard) add("剪贴板")
        if (grantFile) add("文件")
    }.joinToString("、")

    companion object {
        /** 预授权有效期:够对方看到通知并操作,又不长期敞开。 */
        const val TTL_MS: Long = 10 * 60 * 1000L

        fun arm(
            peerId: String,
            peerName: String,
            grantInput: Boolean,
            grantClipboard: Boolean,
            grantFile: Boolean,
            nowMs: Long,
        ): RemoteInvite = RemoteInvite(
            peerId = peerId,
            peerName = peerName,
            grantInput = grantInput,
            grantClipboard = grantClipboard,
            grantFile = grantFile,
            expiresAtMs = nowMs + TTL_MS,
        )

        /**
         * 发给被邀请设备的通知文本(现有加密消息通道)。
         * 明确写清对方要做的动作与预授权范围/时效,不冒充
         * 已建立会话。
         */
        fun inviteMessage(invite: RemoteInvite): String {
            val minutes = (TTL_MS / 60_000).toInt()
            val action = if (invite.grantInput) {
                "请你来操作我的设备。"
            } else {
                "请你查看我的屏幕。"
            }
            return "「远程协助邀请」我想分享我的屏幕," + action +
                "请在 LittleLaw 协助页或我的设备详情里点「请求控制」," +
                "我已预授权(${invite.grantText()}),$minutes 分钟内有效;" +
                "会话建立后我还会经系统弹窗开启屏幕共享。"
        }

        fun cancelMessage(): String =
            "「远程协助邀请」我已取消刚才分享屏幕的邀请," +
                "不用再发起请求控制了。"
    }
}
