package dev.littlelaw.android.core

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

/**
 * 备份与恢复:与 Flutter 现版同格式(app/lib/backup.dart)——
 * zip(identity.crt/identity.key/identity.json/littlelaw.db)
 * 经 llcore_backup_encrypt(LLBK v2 口令加密)。现版导出的备份
 * 本壳可恢复,反之亦然。
 *
 * 安全约束(与现版一致):
 * - 解包白名单:只接受固定 4 个文件名,拒绝路径穿越/重名/多余条目;
 * - 身份三件套缺一即拒绝,绝不与旧私钥/旧证书混搭;
 * - 恢复先全部校验,再把现有文件快照到回滚目录后逐文件替换,
 *   任一步失败用回滚快照还原;
 * - 调用方须先停引擎(EngineRepository 负责),否则 db WAL 未
 *   checkpoint、文件被占用,快照不完整。
 */
object BackupManager {

    val BACKUP_FILES = listOf(
        "littlelaw.db", "identity.crt", "identity.key", "identity.json",
    )
    private val IDENTITY_FILES = listOf("identity.crt", "identity.key", "identity.json")
    private val DB_SIDECARS = listOf("littlelaw.db-wal", "littlelaw.db-shm")

    // 整包在内存加解密(JNI 上限 256MiB),与现版 1GiB 上限的
    // 差异在此明示:超限当场报错,不 OOM 崩进程。
    private const val MAX_TOTAL_BYTES = 200L * 1024 * 1024
    private const val MAX_IDENTITY_BYTES = 256L * 1024
    private const val MAX_ENTRIES = 16

    class BackupException(message: String) : Exception(message)

    /**
     * 打包并加密。引擎须已停止(见类注释)。返回 LLBK 字节。
     * 口令至少 6 字符(与现版一致)。
     */
    fun createBackup(dataDir: File, passphrase: String): ByteArray {
        if (passphrase.length < 6) {
            throw BackupException("备份口令至少 6 个字符")
        }
        val contents = LinkedHashMap<String, ByteArray>()
        var total = 0L
        for (name in BACKUP_FILES) {
            val file = File(dataDir, name)
            if (!file.isFile) {
                throw BackupException("数据文件缺失($name),无法备份")
            }
            if (file.length() > MAX_TOTAL_BYTES) {
                throw BackupException("数据文件 $name 过大,超过备份上限")
            }
            val bytes = file.readBytes()
            total += bytes.size
            if (total > MAX_TOTAL_BYTES) {
                throw BackupException("数据超过备份上限(200 MiB),无法备份")
            }
            contents[name] = bytes
        }
        if (!isSqliteDb(contents.getValue("littlelaw.db"))) {
            throw BackupException("消息库文件异常(非 SQLite 头),无法备份")
        }
        val zipBytes = ByteArrayOutputStream().use { buffer ->
            ZipOutputStream(buffer).use { zip ->
                for ((name, bytes) in contents) {
                    zip.putNextEntry(ZipEntry(name))
                    zip.write(bytes)
                    zip.closeEntry()
                }
            }
            buffer.toByteArray()
        }
        return LlCore.backupEncrypt(passphrase, zipBytes)
    }

    /**
     * 解密并校验备份,返回白名单文件内容。不动现有数据,
     * 校验失败抛 [BackupException] 带具体原因。
     */
    fun decodeBackup(packed: ByteArray, passphrase: String): Map<String, ByteArray> {
        if (packed.size > MAX_TOTAL_BYTES + 1024 * 1024) {
            throw BackupException("备份文件过大,已取消恢复")
        }
        val zipBytes = try {
            LlCore.backupDecrypt(passphrase, packed)
        } catch (e: LlCoreException) {
            throw BackupException("备份解密失败:${e.message}")
        }
        val contents = LinkedHashMap<String, ByteArray>()
        var entries = 0
        ZipInputStream(ByteArrayInputStream(zipBytes)).use { zip ->
            while (true) {
                val entry = zip.nextEntry ?: break
                entries++
                if (entries > MAX_ENTRIES) {
                    throw BackupException("备份条目过多,已取消恢复")
                }
                val name = entry.name
                if (entry.isDirectory) {
                    if (name in BACKUP_FILES) {
                        throw BackupException("备份条目类型异常($name 是目录),已取消恢复")
                    }
                    continue
                }
                if (name !in BACKUP_FILES) {
                    throw BackupException("备份中包含不认识的条目 \"$name\",已取消恢复")
                }
                if (name in contents) {
                    throw BackupException("备份中包含重名条目 \"$name\",已取消恢复")
                }
                val bytes = zip.readBytes()
                if (name in IDENTITY_FILES && bytes.size > MAX_IDENTITY_BYTES) {
                    throw BackupException("备份中身份文件 $name 过大,已取消恢复")
                }
                contents[name] = bytes
                if (contents.values.sumOf { it.size } > MAX_TOTAL_BYTES) {
                    throw BackupException("备份解压后过大,已取消恢复")
                }
            }
        }
        val missing = BACKUP_FILES.filter { it !in contents }
        if (missing.isNotEmpty()) {
            throw BackupException(
                "备份内容不完整(缺 ${missing.joinToString(", ")}),已取消恢复",
            )
        }
        if (!isSqliteDb(contents.getValue("littlelaw.db"))) {
            throw BackupException("备份中消息库异常(非 SQLite 头),已取消恢复")
        }
        // identity.json 至少是合法 JSON 对象,防半截文件混搭。
        val meta = contents.getValue("identity.json").toString(Charsets.UTF_8).trim()
        if (!meta.startsWith("{") || !meta.endsWith("}")) {
            throw BackupException("备份中 identity.json 异常,已取消恢复")
        }
        return contents
    }

    /**
     * 把已校验内容写入数据目录。引擎须已停止。先快照现有
     * 关键文件到 tmp/rollback-<ts>,逐文件写临时文件后 rename;
     * 失败自动回滚并抛错说明。成功后清掉旧 db 的 wal/shm
     * (残留会被 SQLite 当新库日志重放串数据)。
     */
    fun applyRestore(dataDir: File, contents: Map<String, ByteArray>) {
        dataDir.mkdirs()
        val rollback = File(dataDir, "tmp/rollback-${System.currentTimeMillis()}")
        rollback.mkdirs()
        val snapshotNames = BACKUP_FILES + DB_SIDECARS
        try {
            for (name in snapshotNames) {
                val current = File(dataDir, name)
                if (current.isFile) {
                    current.copyTo(File(rollback, name), overwrite = true)
                }
            }
            for (name in BACKUP_FILES) {
                val tmp = File(dataDir, "$name.restore-tmp")
                tmp.writeBytes(contents.getValue(name))
                val target = File(dataDir, name)
                if (target.exists() && !target.delete()) {
                    throw BackupException("无法替换现有文件 $name")
                }
                if (!tmp.renameTo(target)) {
                    tmp.copyTo(target, overwrite = true)
                    tmp.delete()
                }
            }
            for (name in DB_SIDECARS) {
                File(dataDir, name).delete()
            }
        } catch (e: Exception) {
            // 回滚:恢复快照,删掉半成品;回滚失败保留目录供人工恢复。
            var rollbackOk = true
            for (name in snapshotNames) {
                val saved = File(rollback, name)
                val target = File(dataDir, name)
                try {
                    if (saved.isFile) {
                        saved.copyTo(target, overwrite = true)
                    } else if (name in BACKUP_FILES) {
                        target.delete()
                    }
                } catch (e2: Exception) {
                    rollbackOk = false
                }
                File(dataDir, "$name.restore-tmp").delete()
            }
            if (rollbackOk) rollback.deleteRecursively()
            throw BackupException(
                "恢复失败:${e.message}" +
                    if (rollbackOk) "(已回滚到恢复前数据)"
                    else "(回滚也失败,旧数据快照保留在 ${rollback.absolutePath})",
            )
        }
        rollback.deleteRecursively()
    }

    private fun isSqliteDb(bytes: ByteArray): Boolean {
        val header = "SQLite format 3\u0000".toByteArray(Charsets.US_ASCII)
        if (bytes.size < header.size) return false
        return header.indices.all { bytes[it] == header[it] }
    }
}
