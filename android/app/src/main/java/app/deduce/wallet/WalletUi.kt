package app.deduce.wallet

import uniffi.deduce_ffi.BillingFlag
import uniffi.deduce_ffi.Direction
import uniffi.deduce_ffi.MintSummary
import uniffi.deduce_ffi.ModelBalance
import uniffi.deduce_ffi.PhoneMintStatus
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

    /** The mint on this phone: what to start it with, and its status while it runs (null: off). */
    val mintSettings: PhoneMintSettings
    val serving: PhoneMintStatus?
    /** This phone's addresses, for nearby phones to connect to. */
    val lanAddresses: List<String>
    /** Mints nearby phones announce on this network. */
    val nearby: List<NearbyMint>
    /** The wallet is connected to the mint on this phone. */
    val onOwnMint: Boolean get() = serving != null && mintUrl == "http://127.0.0.1:${serving?.port}"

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

    fun startPhoneMint(s: PhoneMintSettings)
    fun stopPhoneMint()
    /** Connect this wallet to the mint on this phone and give it units with vouchers. */
    fun useOwnMint()
    /** A single-use voucher worth [sat] at the mint on this phone, for a friend. */
    fun makeVoucher(sat: ULong, done: (String) -> Unit)
    /** Retry redeeming ecash taken while its mint was unreachable. */
    fun settleOffline()
    /** Look for mints nearby phones announce, while [on]. */
    fun watchNearby(on: Boolean)
}
