package app.deduce.wallet

import android.app.Application
import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import uniffi.deduce_ffi.BillingFlag
import uniffi.deduce_ffi.ChatReply
import uniffi.deduce_ffi.DeduceException
import uniffi.deduce_ffi.DeduceWallet
import uniffi.deduce_ffi.Direction
import uniffi.deduce_ffi.MintSummary
import uniffi.deduce_ffi.ModelBalance
import uniffi.deduce_ffi.PromptCount
import uniffi.deduce_ffi.defaultMaxTokens

/** One prompt and its answer, as shown in the chat list. */
data class Exchange(val model: String, val prompt: String, val reply: ChatReply?, val error: String?)

class WalletViewModel(app: Application) : AndroidViewModel(app), WalletUi {
    private val prefs = app.getSharedPreferences("deduce", Context.MODE_PRIVATE)
    private val dataDir = app.filesDir.resolve("wallet").absolutePath

    override var mintUrl by mutableStateOf(prefs.getString("mint_url", "") ?: "")
        private set
    var wallet by mutableStateOf<DeduceWallet?>(null)
        private set
    override var mint by mutableStateOf<MintSummary?>(null)
        private set
    override var balances by mutableStateOf<List<ModelBalance>>(emptyList())
        private set
    override var model by mutableStateOf(prefs.getString("model", "") ?: "")
        private set
    override var busy by mutableStateOf(false)
        private set
    /** Last error or confirmation, shown in a snackbar. */
    override var notice by mutableStateOf<String?>(null)

    override var promptCount by mutableStateOf<PromptCount?>(null)
        private set
    override val history = mutableStateListOf<Exchange>()
    override var flags by mutableStateOf<List<BillingFlag>>(emptyList())
        private set
    override val connected: Boolean get() = wallet != null && mint != null

    private var countJob: Job? = null

    init {
        if (mintUrl.isNotBlank()) connect(mintUrl)
    }

    override fun maxOutputFor(m: String): UInt = mint?.models?.firstOrNull { it.model == m }?.maxOutputTokens ?: defaultMaxTokens()

    override fun defaultCap(m: String): UInt = minOf(defaultMaxTokens(), maxOutputFor(m))

    override fun selectModel(m: String) {
        model = m
        prefs.edit().putString("model", m).apply()
        promptCount = null
    }

    private fun run(block: suspend () -> Unit) {
        viewModelScope.launch {
            busy = true
            try {
                block()
            } catch (e: DeduceException) {
                notice = e.message
            } catch (e: Exception) {
                notice = e.message ?: e.toString()
            } finally {
                busy = false
            }
        }
    }

    override fun connect(url: String) = run {
        val w = DeduceWallet.open(dataDir, url.trim())
        val info = w.info(true)
        wallet?.close()
        wallet = w
        mint = info
        mintUrl = w.mintUrl()
        prefs.edit().putString("mint_url", mintUrl).apply()
        if (info.models.none { it.model == model }) selectModel(info.models.firstOrNull()?.model ?: "")
        balances = w.balances()
        flags = w.billingFlags(false)
    }

    override fun refresh() = run {
        val w = wallet ?: return@run
        mint = w.info(true)
        balances = w.balances()
        flags = w.billingFlags(false)
    }

    override fun buy(model: String, direction: Direction, token: String, done: () -> Unit) = run {
        val w = wallet ?: return@run
        val units = w.buy(model, direction, token)
        balances = w.balances()
        val unit = if (direction == Direction.INPUT) "in" else "out"
        notice = "Bought $units $model:$unit"
        done()
    }

    /** Count the prompt shortly after the user stops typing. */
    override fun countLater(system: String, prompt: String) {
        countJob?.cancel()
        val w = wallet ?: return
        val m = model
        if (prompt.isBlank() || m.isBlank()) {
            promptCount = null
            return
        }
        countJob = viewModelScope.launch {
            delay(400)
            promptCount = try {
                w.countPrompt(m, system.ifBlank { null }, prompt)
            } catch (e: Exception) {
                null
            }
        }
    }

    override fun ask(system: String, prompt: String, maxTokens: UInt?, done: () -> Unit) {
        val w = wallet ?: return
        val m = model
        run {
            try {
                val r = w.ask(m, system.ifBlank { null }, prompt, maxTokens)
                history.add(0, Exchange(m, prompt, r, null))
                if (r.problems.isNotEmpty()) {
                    flags = w.billingFlags(false)
                    notice = "Billing mismatch: flagged against this mint"
                }
                done()
            } catch (e: DeduceException) {
                history.add(0, Exchange(m, prompt, null, e.message))
            }
            balances = w.balances()
        }
    }

    override fun sendUnits(model: String, direction: Direction, amount: ULong, done: (String) -> Unit) = run {
        val w = wallet ?: return@run
        val token = w.sendUnits(model, direction, amount)
        balances = w.balances()
        done(token)
    }

    override fun receiveUnits(token: String, done: () -> Unit) = run {
        val w = wallet ?: return@run
        val r = w.receiveUnits(token)
        balances = w.balances()
        val unit = if (r.direction == Direction.INPUT) "in" else "out"
        notice = "Received ${r.units} ${r.model}:$unit"
        done()
    }

    override fun onCleared() {
        wallet?.close()
    }
}
