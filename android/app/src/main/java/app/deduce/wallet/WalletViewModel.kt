package app.deduce.wallet

import android.app.Application
import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.deduce_ffi.BillingFlag
import uniffi.deduce_ffi.ChatReply
import uniffi.deduce_ffi.DeduceException
import uniffi.deduce_ffi.DeduceWallet
import uniffi.deduce_ffi.Direction
import uniffi.deduce_ffi.MintSummary
import uniffi.deduce_ffi.ModelBalance
import uniffi.deduce_ffi.PhoneMintStatus
import uniffi.deduce_ffi.PromptCount
import uniffi.deduce_ffi.LocalEngine
import uniffi.deduce_ffi.SplitReply
import uniffi.deduce_ffi.defaultMaxTokens
import uniffi.deduce_ffi.localInferenceAvailable

/** One prompt and its answer, as shown in the chat list. [split] is set when it was split on the phone. */
data class Exchange(val model: String, val prompt: String, val reply: ChatReply?, val error: String?, val split: SplitReply? = null)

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

    private val downloads = ModelDownloads(app, prefs, GEMMA3_4B)
    private val canRunLocal = localInferenceAvailable()
    override val localModel = GEMMA3_4B
    override var local by mutableStateOf(if (canRunLocal) downloads.state() else LocalState.Unsupported)
        private set
    override var setupDone by mutableStateOf(prefs.getBoolean("setup_done", false) || !canRunLocal)
        private set
    override var splitOn by mutableStateOf(prefs.getBoolean("split_on", false))
        private set
    override var wifiOnly by mutableStateOf(prefs.getBoolean("wifi_only", true))
        private set
    override var trustSpecific by mutableStateOf(prefs.getBoolean("trust_specific", false))
        private set
    override val freeBytes: Long get() = downloads.freeBytes()
    private var watchJob: Job? = null

    override var mintSettings by mutableStateOf(loadMintSettings())
        private set
    override var serving by mutableStateOf<PhoneMintStatus?>(OnPhone.mint?.status())
        private set
    override var lanAddresses by mutableStateOf(lanAddresses())
        private set
    override var nearby by mutableStateOf<List<NearbyMint>>(emptyList())
        private set
    private val nearbyMints = NearbyMints(app) { found -> viewModelScope.launch { nearby = found } }
    private var statusJob: Job? = null

    init {
        if (mintUrl.isNotBlank()) connect(mintUrl)
        if (local is LocalState.Downloading || local is LocalState.Verifying) watchDownload()
        if (serving != null) followMint()
    }

    private fun loadMintSettings(): PhoneMintSettings {
        val d = PhoneMintSettings()
        return PhoneMintSettings(
            name = prefs.getString("pm_name", null) ?: d.name,
            port = prefs.getInt("pm_port", d.port),
            inputMsatPerMtok = prefs.getLong("pm_in", d.inputMsatPerMtok),
            outputMsatPerMtok = prefs.getLong("pm_out", d.outputMsatPerMtok),
            maxOutputTokens = prefs.getInt("pm_max_out", d.maxOutputTokens),
            acceptedMints = prefs.getString("pm_accepted", null)?.split("\n")?.filter { it.isNotBlank() } ?: d.acceptedMints,
            maxUnverifiedSat = prefs.getLong("pm_unverified", d.maxUnverifiedSat),
        )
    }

    override fun startPhoneMint(s: PhoneMintSettings) = run {
        mintSettings = s
        prefs.edit()
            .putString("pm_name", s.name).putInt("pm_port", s.port)
            .putLong("pm_in", s.inputMsatPerMtok).putLong("pm_out", s.outputMsatPerMtok)
            .putInt("pm_max_out", s.maxOutputTokens)
            .putString("pm_accepted", s.acceptedMints.joinToString("\n"))
            .putLong("pm_unverified", s.maxUnverifiedSat)
            .apply()
        val m = OnPhone.startMint(getApplication(), s, loadEngine())
        serving = m.status()
        lanAddresses = lanAddresses()
        followMint()
        notice = "Mint running: nearby phones can connect"
    }

    /** Refresh the mint's status while it runs. */
    private fun followMint() {
        statusJob?.cancel()
        statusJob = viewModelScope.launch {
            while (true) {
                val m = OnPhone.mint ?: break
                serving = m.status()
                lanAddresses = lanAddresses()
                delay(2000)
            }
            serving = null
        }
    }

    override fun stopPhoneMint() {
        statusJob?.cancel()
        OnPhone.stopMint(getApplication())
        serving = null
        notice = "Mint stopped. Units sold stay good when it starts again."
    }

    override fun useOwnMint() = run {
        val m = OnPhone.mint ?: return@run
        val url = m.localUrl()
        val w = DeduceWallet.open(dataDir, url)
        val info = w.info(true)
        wallet?.close()
        wallet = w
        mint = info
        mintUrl = w.mintUrl()
        prefs.edit().putString("mint_url", mintUrl).apply()
        selectModel(info.models.first().model)
        // Free for the owner: enough for a few dozen questions.
        w.buy(model, Direction.INPUT, m.voucherForUnits(Direction.INPUT, 100_000uL))
        w.buy(model, Direction.OUTPUT, m.voucherForUnits(Direction.OUTPUT, 50_000uL))
        balances = w.balances()
        flags = w.billingFlags(false)
        notice = "This wallet now uses the mint on this phone"
    }

    override fun makeVoucher(sat: ULong, done: (String) -> Unit) {
        val m = OnPhone.mint ?: return
        done(m.voucher(sat))
    }

    override fun settleOffline() = run {
        val m = OnPhone.mint ?: return@run
        val before = m.status()
        val after = m.settle()
        serving = after
        val redeemed = after.settledSat - before.settledSat
        val lost = after.lostSat - before.lostSat
        notice = when {
            redeemed == 0uL && lost == 0uL && after.pendingTokens > 0u -> "Issuing mints still unreachable; will keep trying"
            lost > 0uL -> "Redeemed $redeemed sat; $lost sat had already been spent elsewhere"
            else -> "Redeemed $redeemed sat"
        }
    }

    override fun watchNearby(on: Boolean) {
        if (on) nearbyMints.start() else nearbyMints.stop()
    }

    override fun finishSetup(useLocal: Boolean, wifiOnly: Boolean) {
        prefs.edit().putBoolean("setup_done", true).apply()
        setupDone = true
        if (useLocal) {
            setSplit(true)
            downloadModel(wifiOnly)
        }
    }

    override fun downloadModel(wifiOnly: Boolean) {
        this.wifiOnly = wifiOnly
        prefs.edit().putBoolean("wifi_only", wifiOnly).apply()
        val err = downloads.start(wifiOnly)
        if (err != null) {
            local = LocalState.Failed(err)
            notice = err
        } else {
            local = downloads.state()
            watchDownload()
        }
    }

    /** Follow the download until it is done, then check and install it. */
    private fun watchDownload() {
        watchJob?.cancel()
        watchJob = viewModelScope.launch {
            while (true) {
                val st = downloads.state()
                if (st == LocalState.Verifying) {
                    local = st
                    local = withContext(Dispatchers.IO) { downloads.verify() }
                    if (local == LocalState.Ready) notice = "${localModel.name} is ready: questions are split on this phone"
                    break
                }
                local = st
                if (st !is LocalState.Downloading) break
                delay(1000)
            }
        }
    }

    override fun cancelDownload() {
        watchJob?.cancel()
        downloads.cancel()
        local = LocalState.Absent
    }

    override fun removeModel() {
        watchJob?.cancel()
        statusJob?.cancel()
        serving = null
        OnPhone.close(getApplication())
        downloads.remove()
        local = LocalState.Absent
        setSplit(false)
        notice = "Removed ${localModel.name}; chats go straight to the mint"
    }

    override fun setSplit(on: Boolean) {
        splitOn = on
        prefs.edit().putBoolean("split_on", on).apply()
    }

    override fun setTrust(on: Boolean) {
        trustSpecific = on
        prefs.edit().putBoolean("trust_specific", on).apply()
    }

    private suspend fun loadEngine(): LocalEngine {
        val path = downloads.file?.absolutePath ?: throw IllegalStateException("No model file")
        local = LocalState.Loading
        try {
            return OnPhone.engine(path, localModel.nCtx)
        } finally {
            local = downloads.state()
        }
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
        if (splitting) return askSplit(w, m, prompt, maxTokens, done)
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

    /** Split on the phone, send the fragments, stitch on the phone. */
    private fun askSplit(w: DeduceWallet, m: String, prompt: String, maxTokens: UInt?, done: () -> Unit) = run {
        try {
            val e = loadEngine()
            val r = w.askSplit(e, m, prompt, maxTokens, trustSpecific)
            history.add(0, Exchange(m, prompt, null, null, r))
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
        nearbyMints.stop()
        // The model and the mint outlive this screen (see OnPhone).
        wallet?.close()
    }
}
