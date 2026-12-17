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
}
