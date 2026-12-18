package app.deduce.wallet

import uniffi.deduce_ffi.BillingFlag
import uniffi.deduce_ffi.Direction
import uniffi.deduce_ffi.MintSummary
import uniffi.deduce_ffi.ModelBalance
import uniffi.deduce_ffi.PromptCount

/**
 * What the screens read and do. [WalletViewModel] implements it over the
 * Rust core; screenshot tests implement it with fixed data, so the UI can be
 * rendered without a phone or a mint.
 */
interface WalletUi {
    val mintUrl: String
    val connected: Boolean
    val mint: MintSummary?
    val balances: List<ModelBalance>
    val model: String
    val busy: Boolean
    var notice: String?
    val promptCount: PromptCount?
    val history: List<Exchange>
    /** Bills from the current mint that broke its published rule. */
    val flags: List<BillingFlag>

    /** False until the user has answered the first-run question about local inference. */
    val setupDone: Boolean
    /** The model local inference downloads. */
    val localModel: LocalModelSpec
    val local: LocalState
    /** Split questions on the phone (when the model is ready). */
    val splitOn: Boolean
    /** Download only over Wi-Fi. */
    val wifiOnly: Boolean
    /** Send fragments the planner marks specific to the mint. */
    val trustSpecific: Boolean
    /** Bytes free where the model goes. */
    val freeBytes: Long
    /** Chats will be split on the phone. */
    val splitting: Boolean get() = splitOn && local == LocalState.Ready

    fun balanceFor(m: String): ModelBalance? = balances.firstOrNull { it.model == m }
    fun maxOutputFor(m: String): UInt
    fun defaultCap(m: String): UInt

    fun selectModel(m: String)
    fun connect(url: String)
    fun refresh()
    fun buy(model: String, direction: Direction, token: String, done: () -> Unit)
    fun countLater(system: String, prompt: String)
    fun ask(system: String, prompt: String, maxTokens: UInt?, done: () -> Unit)
    fun sendUnits(model: String, direction: Direction, amount: ULong, done: (String) -> Unit)
    fun receiveUnits(token: String, done: () -> Unit)

    /** Answer the first-run question. Yes starts the download. */
    fun finishSetup(useLocal: Boolean, wifiOnly: Boolean)
    fun downloadModel(wifiOnly: Boolean)
    fun cancelDownload()
    fun removeModel()
    fun setSplit(on: Boolean)
    fun setTrust(on: Boolean)
}
