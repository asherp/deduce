package app.deduce.wallet

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExposedDropdownMenuBox
import androidx.compose.material3.ExposedDropdownMenuDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MenuAnchorType
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.viewmodel.compose.viewModel
import uniffi.deduce_ffi.CompactionAdvice
import uniffi.deduce_ffi.Direction
import uniffi.deduce_ffi.ModelPrice
import uniffi.deduce_ffi.PhoneMintStatus
import uniffi.deduce_ffi.SplitReply

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()) {
                App()
            }
        }
    }
}

private enum class Tab(val label: String, val glyph: String) { Chat("Chat", "💬"), Buy("Buy", "＋"), Mint("Mint", "⚙"), Privacy("Privacy", "🔒"), Share("Share", "📡") }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun App(vm: WalletUi = viewModel<WalletViewModel>(), initialTab: Int? = null, setupStep: Int = 0) {
    if (!vm.setupDone) {
        Scaffold { pad -> Column(Modifier.padding(pad).fillMaxSize()) { SetupScreen(vm, setupStep) } }
        return
    }
    var tab by rememberSaveable { mutableStateOf(initialTab?.let { Tab.entries[it] } ?: if (vm.mintUrl.isBlank()) Tab.Mint else Tab.Chat) }
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(vm.notice) {
        vm.notice?.let {
            snackbar.showSnackbar(it)
            vm.notice = null
        }
    }
    Scaffold(
        topBar = {
            TopAppBar(title = {
                Column {
                    Text(vm.mint?.name ?: "Deduce")
                    val b = vm.balanceFor(vm.model)
                    if (b != null) {
                        Text("${vm.model}: ${b.input} in · ${b.output} out", style = MaterialTheme.typography.labelMedium)
                    }
                }
            })
        },
        bottomBar = {
            NavigationBar {
                Tab.entries.forEach { t ->
                    NavigationBarItem(selected = tab == t, onClick = { tab = t }, icon = { Text(t.glyph) }, label = { Text(t.label) })
                }
            }
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { pad ->
        Column(Modifier.padding(pad).fillMaxSize().imePadding()) {
            if (vm.busy) LinearProgressIndicator(Modifier.fillMaxWidth()) else Spacer(Modifier.height(4.dp))
            when (tab) {
                Tab.Chat -> ChatScreen(vm)
                Tab.Buy -> BuyScreen(vm)
                Tab.Mint -> MintScreen(vm)
                Tab.Privacy -> PrivacyScreen(vm)
                Tab.Share -> ShareScreen(vm)
            }
        }
    }
}

@Composable
private fun NeedsMint(vm: WalletUi, content: @Composable () -> Unit) {
    if (!vm.connected) {
        Text("Connect to a mint first (Mint tab).", Modifier.padding(16.dp))
    } else {
        content()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ModelPicker(vm: WalletUi) {
    val models = vm.mint?.models ?: emptyList()
    var open by remember { mutableStateOf(false) }
    ExposedDropdownMenuBox(expanded = open, onExpandedChange = { open = it }) {
        OutlinedTextField(
            value = vm.model,
            onValueChange = {},
            readOnly = true,
            label = { Text("Model") },
            trailingIcon = { ExposedDropdownMenuDefaults.TrailingIcon(expanded = open) },
            modifier = Modifier.menuAnchor(MenuAnchorType.PrimaryNotEditable).fillMaxWidth(),
        )
        ExposedDropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            models.forEach { m ->
                val b = vm.balanceFor(m.model)
                DropdownMenuItem(
                    text = { Text("${m.model}  (${b?.input ?: 0} in, ${b?.output ?: 0} out)") },
                    onClick = {
                        vm.selectModel(m.model)
                        open = false
                    },
                )
            }
        }
    }
}

@Composable
private fun ChatScreen(vm: WalletUi) = NeedsMint(vm) {
    var prompt by rememberSaveable { mutableStateOf("") }
    var system by rememberSaveable { mutableStateOf("") }
    var showSystem by rememberSaveable { mutableStateOf(false) }
    var cap by rememberSaveable(vm.model) { mutableStateOf(vm.defaultCap(vm.model).toString()) }
    LaunchedEffect(prompt, system, vm.model) { vm.countLater(system, prompt) }

    Column(Modifier.padding(horizontal = 16.dp)) {
        ModelPicker(vm)
        Spacer(Modifier.height(8.dp))
        if (vm.local == LocalState.Ready || vm.local == LocalState.Loading) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Split on this phone", style = MaterialTheme.typography.titleSmall)
                    Text(
                        if (vm.splitOn) "${vm.localModel.name} splits and scrubs each question; the mint gets fragments" else "Off: the whole prompt goes to the mint",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
                Switch(checked = vm.splitOn, onCheckedChange = { vm.setSplit(it) })
            }
        }
        if (vm.splitting) {
            // A system prompt can carry anything; split mode sends only fragments.
        } else if (showSystem) {
            OutlinedTextField(system, { system = it }, label = { Text("System prompt (optional)") }, modifier = Modifier.fillMaxWidth(), maxLines = 3)
        } else {
            TextButton(onClick = { showSystem = true }) { Text("Add system prompt") }
        }
        OutlinedTextField(prompt, { prompt = it }, label = { Text("Prompt") }, modifier = Modifier.fillMaxWidth(), minLines = 2, maxLines = 6)
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
            OutlinedTextField(
                cap,
                { cap = it.filter(Char::isDigit) },
                label = { Text(if (vm.splitting) "Cap / fragment" else "Output cap") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.width(130.dp),
            )
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                val c = vm.promptCount
                Text(
                    when {
                        vm.splitting && vm.busy -> "Splitting, sending, stitching… (a few minutes)"
                        vm.splitting -> "Fragments are counted after the split"
                        c == null -> "Prompt: –"
                        c.exact && c.cached > 0uL -> "Prompt: ${c.tokens} tokens, ${c.cached} cached: bill ≤ ${c.inputUnits} in"
                        c.exact -> "Prompt: ${c.tokens} tokens"
                        else -> "Prompt: ~${c.tokens} tokens (estimate)"
                    },
                    style = MaterialTheme.typography.bodySmall,
                )
                Text("Max ${vm.maxOutputFor(vm.model)} out; unused comes back", style = MaterialTheme.typography.bodySmall)
            }
            Button(
                enabled = !vm.busy && prompt.isNotBlank() && vm.model.isNotBlank(),
                onClick = { vm.ask(if (vm.splitting) "" else system, prompt, cap.toUIntOrNull()) { prompt = "" } },
            ) { Text("Send") }
        }
        CompactionHint(vm)
        HorizontalDivider(Modifier.padding(vertical = 8.dp))
        LazyColumn(verticalArrangement = Arrangement.spacedBy(8.dp), contentPadding = PaddingValues(bottom = 16.dp)) {
            items(vm.history) { ex -> ExchangeCard(ex) }
        }
    }
}

/** The mint's compaction advice, once the prompt passes its thresholds. */
@Composable
private fun CompactionHint(vm: WalletUi) {
    val c = vm.promptCount ?: return
    val h = vm.mint?.models?.firstOrNull { it.model == vm.model }?.compaction ?: return
    val text = when (c.advice) {
        CompactionAdvice.KEEP -> return
        CompactionAdvice.COMPACT_NOW ->
            "Past this mint's ${tok(h.triggerTokens)} compaction trigger: a summary pays for itself after ${h.breakevenTurns} turns"
        CompactionAdvice.LOG2 ->
            "Past ${tok(h.log2SwitchTokens ?: 0uL)}: this mint suggests log2 compaction, ${h.summaryBlockTokens}-token summary blocks"
    }
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.tertiary, modifier = Modifier.padding(top = 6.dp))
}

@Composable
private fun ExchangeCard(ex: Exchange) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp)) {
            Text(ex.prompt, style = MaterialTheme.typography.labelLarge)
            Spacer(Modifier.height(6.dp))
            val r = ex.reply
            val split = ex.split
            if (split != null) {
                SplitDetails(ex.model, split)
            } else if (r != null) {
                SelectionContainer { Text(r.content) }
                Spacer(Modifier.height(6.dp))
                val estimate = if (r.countExact) "" else " · prompt count was an estimate"
                val cached = if (r.cachedTokens > 0uL) " (${r.cachedTokens} of ${r.billedPromptTokens} prompt tokens cached)" else ""
                Text(
                    "${ex.model} · billed ${r.billedInput} in$cached + ${r.billedOutput} out · " +
                        "back ${r.inputChange} in + ${r.change} out · ${r.costMsat} msat$estimate",
                    style = MaterialTheme.typography.bodySmall,
                )
                if (r.problems.isEmpty()) {
                    Text("Bill checked against the mint's rules", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                } else {
                    Text("Billing mismatch, flagged against this mint:", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    r.problems.forEach { Text("• $it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error) }
                }
            } else {
                Text(ex.error ?: "failed", color = MaterialTheme.colorScheme.error)
            }
        }
    }
}

@Composable
private fun SplitDetails(model: String, s: SplitReply) {
    SelectionContainer { Text(s.content) }
    Spacer(Modifier.height(6.dp))
    val sent = s.fragments.count { !it.onPhone }
    val here = s.fragments.size - sent
    Text(
        "🔒 Split on this phone into ${s.fragments.size} fragments: $sent sent to the mint, $here answered here · " +
            "plan ${s.planMs / 1000u} s, stitch ${s.stitchMs / 1000u} s",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.primary,
    )
    if (sent > 0) {
        Text("$model · billed ${s.billedInput} in + ${s.billedOutput} out · ${s.costMsat} msat", style = MaterialTheme.typography.bodySmall)
    }
    Spacer(Modifier.height(4.dp))
    Text("What left the phone", style = MaterialTheme.typography.labelMedium)
    s.fragments.forEach { f ->
        val where = if (f.onPhone) "📱 kept" else "→ mint"
        val err = f.error?.let { " (failed: $it)" } ?: ""
        Text("$where · ${f.text}$err", style = MaterialTheme.typography.bodySmall, color = if (f.error != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant)
    }
    if (s.problems.isNotEmpty()) {
        Text("Billing mismatch, flagged against this mint:", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        s.problems.forEach { Text("• $it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error) }
    }
}

private fun pct(ppm: UInt): String {
    val p = ppm.toDouble() / 10_000.0
    return if (p == Math.floor(p)) "${p.toLong()}%" else "$p%"
}

private fun tok(n: ULong): String = if (n >= 1024uL && n % 1024uL == 0uL) "${n / 1024uL}k" else n.toString()

private fun pctRound(ppm: UInt) = "${(ppm.toDouble() / 10_000.0).toInt()}%"

private fun sat(msatPerMtok: ULong): String {
    val s = msatPerMtok.toDouble() / 1000.0
    return if (s % 1.0 == 0.0) "%.0f".format(s) else "%.3f".format(s)
}

private fun clipboardText(ctx: Context): String? {
    val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    return cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(ctx)?.toString()
}

private fun copy(ctx: Context, text: String) {
    val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    cm.setPrimaryClip(ClipData.newPlainText("cashu token", text))
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun DirectionPicker(dir: Direction, onChange: (Direction) -> Unit) {
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
        listOf(Direction.INPUT to "Input tokens", Direction.OUTPUT to "Output tokens").forEachIndexed { i, (d, label) ->
            SegmentedButton(selected = dir == d, onClick = { onChange(d) }, shape = SegmentedButtonDefaults.itemShape(i, 2)) { Text(label) }
        }
    }
}

@Composable
private fun BuyScreen(vm: WalletUi) = NeedsMint(vm) {
    val ctx = LocalContext.current
    var dir by rememberSaveable { mutableStateOf(Direction.INPUT) }
    var token by rememberSaveable { mutableStateOf("") }
    val price: ModelPrice? = vm.mint?.models?.firstOrNull { it.model == vm.model }
    Column(Modifier.padding(16.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        ModelPicker(vm)
        DirectionPicker(dir) { dir = it }
        if (price != null) {
            val p = if (dir == Direction.INPUT) price.inputMsatPerMtok else price.outputMsatPerMtok
            val perSat = if (p > 0uL) 1_000_000_000uL / p else 0uL
            Text("${sat(p)} sat per million tokens · 1 sat buys $perSat tokens", style = MaterialTheme.typography.bodyMedium)
        }
        Text(
            "Pay with sat ecash from: " + (vm.mint?.acceptedMints?.joinToString(", ") ?: ""),
            style = MaterialTheme.typography.bodySmall,
        )
        OutlinedTextField(token, { token = it.trim() }, label = { Text("cashuA… / cashuB… token") }, modifier = Modifier.fillMaxWidth(), maxLines = 4)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = { clipboardText(ctx)?.let { token = it.trim() } }) { Text("Paste") }
            Button(enabled = !vm.busy && token.isNotBlank(), onClick = { vm.buy(vm.model, dir, token) { token = "" } }) { Text("Buy") }
        }
        HorizontalDivider()
        Text("Balances at this mint", style = MaterialTheme.typography.titleSmall)
        vm.balances.forEach { b -> Text("${b.model}: ${b.input} in · ${b.output} out", fontFamily = FontFamily.Monospace) }
    }
}

@Composable
private fun MintScreen(vm: WalletUi) {
    val ctx = LocalContext.current
    var url by rememberSaveable { mutableStateOf(vm.mintUrl.ifBlank { "http://192.168.1.10:3338" }) }
    var receive by rememberSaveable { mutableStateOf("") }
    var sendAmount by rememberSaveable { mutableStateOf("") }
    var sendDir by rememberSaveable { mutableStateOf(Direction.OUTPUT) }
    var sent by rememberSaveable { mutableStateOf<String?>(null) }
    Column(Modifier.padding(16.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        OutlinedTextField(url, { url = it }, label = { Text("Mint URL") }, singleLine = true, modifier = Modifier.fillMaxWidth())
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(enabled = !vm.busy, onClick = { vm.connect(url) }) { Text("Connect") }
            OutlinedButton(enabled = !vm.busy && vm.connected, onClick = { vm.refresh() }) { Text("Refresh") }
        }
        NearbyList(vm) { url = it; vm.connect(it) }
        val m = vm.mint ?: return@Column
        Card(Modifier.fillMaxWidth(), colors = CardDefaults.cardColors()) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(m.name, style = MaterialTheme.typography.titleMedium)
                Text(m.url, style = MaterialTheme.typography.bodySmall)
                m.operator?.let { Text("Operator: $it", style = MaterialTheme.typography.bodySmall) }
                m.jurisdiction?.let { Text("Jurisdiction: $it", style = MaterialTheme.typography.bodySmall) }
                Spacer(Modifier.height(4.dp))
                Text("Models (sat per million tokens)", style = MaterialTheme.typography.titleSmall)
                m.models.forEach { p ->
                    Text(
                        "${p.model}: in ${sat(p.inputMsatPerMtok)}, out ${sat(p.outputMsatPerMtok)}, max out ${p.maxOutputTokens}",
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    Text("tokenizer: ${p.tokenizer}", style = MaterialTheme.typography.bodySmall)
                    p.cache?.let { c ->
                        Text(
                            "cached input ${pct(c.cachedInputPpm)} of a unit · ${c.ttlSecs} s TTL · ${c.blockTokens}-token blocks · min ${c.minPrefixTokens}",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    p.compaction?.let { h ->
                        val log2 = h.log2SwitchTokens?.let { s ->
                            val extra = h.log2PremiumPpm?.let { " (+${pctRound(it)} cost)" } ?: ""
                            " · log2 past ${tok(s)}, ${h.summaryBlockTokens}-token blocks$extra"
                        } ?: ""
                        Text(
                            "compact at ${tok(h.triggerTokens)} tokens, pays off after ${h.breakevenTurns} turns$log2",
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                Spacer(Modifier.height(4.dp))
                Text("Billing checks", style = MaterialTheme.typography.titleSmall)
                if (vm.flags.isEmpty()) {
                    Text("Every bill from this mint matched its published rules", style = MaterialTheme.typography.bodySmall)
                } else {
                    Text(
                        "${vm.flags.size} bill${if (vm.flags.size == 1) "" else "s"} broke this mint's rules:",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.error,
                    )
                    vm.flags.takeLast(3).forEach { f ->
                        Text("${f.model}: ${f.problems.joinToString("; ")}", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    }
                }
                Spacer(Modifier.height(4.dp))
                Text("Accepts ecash from", style = MaterialTheme.typography.titleSmall)
                m.acceptedMints.forEach { Text(it, style = MaterialTheme.typography.bodySmall) }
            }
        }
        HorizontalDivider()
        Text("Move units between wallets", style = MaterialTheme.typography.titleSmall)
        Text(
            "Units live only on this phone. To keep them through an uninstall, send them out as a token and receive it elsewhere.",
            style = MaterialTheme.typography.bodySmall,
        )
        OutlinedTextField(receive, { receive = it.trim() }, label = { Text("Receive: paste a unit token") }, modifier = Modifier.fillMaxWidth(), maxLines = 3)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = { clipboardText(ctx)?.let { receive = it.trim() } }) { Text("Paste") }
            Button(enabled = !vm.busy && receive.isNotBlank(), onClick = { vm.receiveUnits(receive) { receive = "" } }) { Text("Receive") }
        }
        ModelPicker(vm)
        DirectionPicker(sendDir) { sendDir = it }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                sendAmount,
                { sendAmount = it.filter(Char::isDigit) },
                label = { Text("Units") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.width(140.dp),
            )
            Button(enabled = !vm.busy && sendAmount.isNotBlank(), onClick = {
                vm.sendUnits(vm.model, sendDir, sendAmount.toULong()) {
                    sent = it
                    copy(ctx, it)
                    vm.notice = "Token copied to clipboard"
                }
            }) { Text("Send out") }
        }
        sent?.let { SelectionContainer { Text(it, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace) } }
    }
}

/** First run: offer local inference before anything else. Step 1 confirms the download. */
@Composable
private fun SetupScreen(vm: WalletUi, initialStep: Int) {
    var step by rememberSaveable { mutableStateOf(initialStep) }
    var wifi by rememberSaveable { mutableStateOf(vm.wifiOnly) }
    val m = vm.localModel
    Column(Modifier.padding(24.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Text("Deduce", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary)
        if (step == 0) {
            Text("Keep more of your questions on this phone?", style = MaterialTheme.typography.headlineSmall)
            Text(
                "With local inference, a small model on this phone splits each question into harmless fragments and takes out " +
                    "names, places and numbers before anything is paid for or sent. Each fragment goes to the mint as a separate, " +
                    "unrelated request. The model then puts the answers back together here.",
                style = MaterialTheme.typography.bodyMedium,
            )
            Text(
                "Without it, each prompt goes to the mint whole, as it does today. Either way the mint never learns who you are.",
                style = MaterialTheme.typography.bodyMedium,
            )
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("${m.name} · ${gb(m.bytes)} download", style = MaterialTheme.typography.titleSmall)
                    Text("Not part of the app: it is downloaded only if you choose this, and you can remove it later in the Privacy tab.", style = MaterialTheme.typography.bodySmall)
                    Text("Each private question takes a few minutes on the phone and costs a few more units (one request per fragment).", style = MaterialTheme.typography.bodySmall)
                }
            }
            Button(onClick = { step = 1 }, modifier = Modifier.fillMaxWidth()) { Text("Set up local inference") }
            OutlinedButton(onClick = { vm.finishSetup(false, wifi) }, modifier = Modifier.fillMaxWidth()) { Text("Not now") }
        } else {
            Text("Download ${m.name}?", style = MaterialTheme.typography.headlineSmall)
            Text("${gb(m.bytes)} from Hugging Face (ggml-org/gemma-3-4b-it-GGUF), checked against its SHA-256 before use.", style = MaterialTheme.typography.bodyMedium)
            val free = vm.freeBytes
            val enough = free >= m.bytes + 300_000_000L
            Text(
                "This phone has ${gb(free)} free" + if (enough) "." else "; free up some space first.",
                style = MaterialTheme.typography.bodyMedium,
                color = if (enough) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.error,
            )
            Row(verticalAlignment = Alignment.CenterVertically) {
                Checkbox(checked = wifi, onCheckedChange = { wifi = it })
                Column {
                    Text("Only download on Wi-Fi", style = MaterialTheme.typography.bodyLarge)
                    Text("It pauses off Wi-Fi and picks up where it stopped.", style = MaterialTheme.typography.bodySmall)
                }
            }
            Text("The download keeps going if you leave the app. Until it finishes, chats go straight to the mint.", style = MaterialTheme.typography.bodySmall)
            Button(enabled = enough, onClick = { vm.finishSetup(true, wifi) }, modifier = Modifier.fillMaxWidth()) { Text("Download ${gb(m.bytes)}") }
            OutlinedButton(onClick = { step = 0 }, modifier = Modifier.fillMaxWidth()) { Text("Back") }
        }
    }
}

@Composable
private fun PrivacyScreen(vm: WalletUi) {
    val m = vm.localModel
    var wifi by rememberSaveable { mutableStateOf(vm.wifiOnly) }
    Column(Modifier.padding(16.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Local inference", style = MaterialTheme.typography.titleMedium)
        Text(
            "A model on this phone splits each question into fragments and swaps names and specifics for placeholders. " +
                "Only the fragments are paid for and sent; the answer is put together here.",
            style = MaterialTheme.typography.bodySmall,
        )
        Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("${m.name} · ${gb(m.bytes)}", style = MaterialTheme.typography.titleSmall)
                when (val st = vm.local) {
                    LocalState.Unsupported -> Text("This build has no on-phone model runtime.", style = MaterialTheme.typography.bodySmall)
                    LocalState.Absent, is LocalState.Failed -> {
                        if (st is LocalState.Failed) Text(st.message, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                        Text("Not downloaded. Chats go straight to the mint.", style = MaterialTheme.typography.bodySmall)
                        Text("${gb(vm.freeBytes)} free on this phone", style = MaterialTheme.typography.bodySmall)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Checkbox(checked = wifi, onCheckedChange = { wifi = it })
                            Text("Only download on Wi-Fi", style = MaterialTheme.typography.bodyMedium)
                        }
                        Button(enabled = !vm.busy, onClick = { vm.downloadModel(wifi) }) {
                            Text(if (st is LocalState.Failed) "Try again (${gb(m.bytes)})" else "Download (${gb(m.bytes)})")
                        }
                    }
                    is LocalState.Downloading -> {
                        LinearProgressIndicator(progress = { if (st.total > 0) st.done.toFloat() / st.total else 0f }, modifier = Modifier.fillMaxWidth())
                        Text("${gb(st.done)} of ${gb(st.total)}" + (st.waiting?.let { " · $it" } ?: ""), style = MaterialTheme.typography.bodySmall)
                        Text(if (vm.wifiOnly) "Wi-Fi only" else "Any network", style = MaterialTheme.typography.bodySmall)
                        OutlinedButton(onClick = { vm.cancelDownload() }) { Text("Cancel download") }
                    }
                    LocalState.Verifying -> {
                        LinearProgressIndicator(Modifier.fillMaxWidth())
                        Text("Checking the download against its SHA-256…", style = MaterialTheme.typography.bodySmall)
                    }
                    LocalState.Ready, LocalState.Loading -> {
                        Text(if (st == LocalState.Loading) "Loading into memory…" else "On this phone and checked.", style = MaterialTheme.typography.bodySmall)
                        SettingRow("Split questions on this phone", "Off sends each prompt to the mint whole", vm.splitOn) { vm.setSplit(it) }
                        SettingRow(
                            "Send specific fragments to the mint",
                            "Fragments that still carry something real after scrubbing. Off answers them on the phone instead.",
                            vm.trustSpecific,
                        ) { vm.setTrust(it) }
                        OutlinedButton(enabled = !vm.busy, onClick = { vm.removeModel() }) { Text("Remove model (frees ${gb(m.bytes)})") }
                    }
                }
            }
        }
        Text(
            "All fragments go to the mint you are connected to, in random order with a random wait between them. " +
                "Spreading them over several mints comes once the wallet knows more than one.",
            style = MaterialTheme.typography.bodySmall,
        )
    }
}

@Composable
private fun SettingRow(title: String, detail: String, on: Boolean, set: (Boolean) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.bodyLarge)
            Text(detail, style = MaterialTheme.typography.bodySmall)
        }
        Spacer(Modifier.width(8.dp))
        Switch(checked = on, onCheckedChange = set)
    }
}

/** Mints nearby phones announce on this network (another phone's Share tab). */
@Composable
private fun NearbyList(vm: WalletUi, connect: (String) -> Unit) {
    DisposableEffect(Unit) {
        vm.watchNearby(true)
        onDispose { vm.watchNearby(false) }
    }
    if (vm.nearby.isEmpty()) return
    Text("Nearby", style = MaterialTheme.typography.titleSmall)
    vm.nearby.forEach { n ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("📡 ${n.name}", style = MaterialTheme.typography.bodyLarge)
                Text(n.url, style = MaterialTheme.typography.bodySmall)
            }
            OutlinedButton(enabled = !vm.busy && n.url != vm.mintUrl, onClick = { connect(n.url) }) {
                Text(if (n.url == vm.mintUrl) "Connected" else "Connect")
            }
        }
    }
}

private fun satPerM(msatPerMtok: Long) = sat(msatPerMtok.toULong())

private fun msatPerMtok(satText: String): Long? = satText.toDoubleOrNull()?.takeIf { it > 0 }?.let { Math.round(it * 1000) }

/** Run a mint on this phone so nearby phones can use its model, no internet needed. */
@Composable
private fun ShareScreen(vm: WalletUi) {
    val ctx = LocalContext.current
    Column(Modifier.padding(16.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Share this phone's model", style = MaterialTheme.typography.titleMedium)
        Text(
            "Run a mint on this phone. Phones on the same Wi-Fi, or on this phone's hotspot, buy units from it and ask " +
                "${vm.localModel.name} here. Nothing needs the internet: the model, the mint and the payments all stay between the phones.",
            style = MaterialTheme.typography.bodySmall,
        )
        if (vm.local != LocalState.Ready && vm.local != LocalState.Loading) {
            Card(Modifier.fillMaxWidth()) {
                Text(
                    "Download ${vm.localModel.name} in the Privacy tab first (${gb(vm.localModel.bytes)}). The mint serves that model.",
                    style = MaterialTheme.typography.bodyMedium,
                    modifier = Modifier.padding(12.dp),
                )
            }
            return@Column
        }
        val st = vm.serving
        if (st == null) MintSetup(vm) else MintRunning(vm, st, ctx)
    }
}

@Composable
private fun MintSetup(vm: WalletUi) {
    val d = vm.mintSettings
    var name by rememberSaveable { mutableStateOf(d.name) }
    var inSat by rememberSaveable { mutableStateOf(satPerM(d.inputMsatPerMtok)) }
    var outSat by rememberSaveable { mutableStateOf(satPerM(d.outputMsatPerMtok)) }
    var accepted by rememberSaveable { mutableStateOf(d.acceptedMints.ifEmpty { vm.mint?.acceptedMints ?: emptyList() }.joinToString("\n")) }
    var cap by rememberSaveable { mutableStateOf(d.maxUnverifiedSat.toString()) }
    OutlinedTextField(name, { name = it }, label = { Text("Name nearby phones see") }, singleLine = true, modifier = Modifier.fillMaxWidth())
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(inSat, { inSat = it }, label = { Text("Input, sat / M") }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal), modifier = Modifier.weight(1f))
        OutlinedTextField(outSat, { outSat = it }, label = { Text("Output, sat / M") }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal), modifier = Modifier.weight(1f))
    }
    Text("Price per million tokens. Your own wallet and anyone you give a voucher pay nothing.", style = MaterialTheme.typography.bodySmall)
    OutlinedTextField(accepted, { accepted = it }, label = { Text("Accept sat ecash from (one mint per line)") }, modifier = Modifier.fillMaxWidth(), minLines = 2, maxLines = 4)
    OutlinedTextField(cap, { cap = it.filter(Char::isDigit) }, label = { Text("Unchecked ecash limit, sat") }, singleLine = true,
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number), modifier = Modifier.fillMaxWidth())
    Text(
        "With no internet, this phone cannot ask those mints whether ecash was already spent. It still takes ecash they signed " +
            "(checked with their keys, saved while online), up to this limit, and redeems it once it is back online. " +
            "If someone spent it twice, that is your loss.",
        style = MaterialTheme.typography.bodySmall,
    )
    val inP = msatPerMtok(inSat)
    val outP = msatPerMtok(outSat)
    Button(
        enabled = !vm.busy && inP != null && outP != null && name.isNotBlank(),
        onClick = {
            vm.startPhoneMint(
                d.copy(
                    name = name.trim(),
                    inputMsatPerMtok = inP!!,
                    outputMsatPerMtok = outP!!,
                    acceptedMints = accepted.lines().map { it.trim() }.filter { it.isNotBlank() },
                    maxUnverifiedSat = cap.toLongOrNull() ?: 0L,
                ),
            )
        },
        modifier = Modifier.fillMaxWidth(),
    ) { Text("Start the mint") }
    Text("Keeps running with the screen off, with a notification, until you stop it. Each question runs ${vm.localModel.name} here, one at a time.", style = MaterialTheme.typography.bodySmall)
}

@Composable
private fun MintRunning(vm: WalletUi, st: PhoneMintStatus, ctx: Context) {
    var voucherSat by rememberSaveable { mutableStateOf("20") }
    var voucher by rememberSaveable { mutableStateOf<String?>(null) }
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text("📡 ${vm.mintSettings.name}", style = MaterialTheme.typography.titleMedium)
            Text("Serving ${vm.localModel.name} as gemma3-4b", style = MaterialTheme.typography.bodySmall)
            Spacer(Modifier.height(4.dp))
            Text("Nearby phones connect to", style = MaterialTheme.typography.titleSmall)
            if (vm.lanAddresses.isEmpty()) {
                Text("No Wi-Fi or hotspot right now. Turn on the hotspot or join a Wi-Fi network.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
            }
            vm.lanAddresses.forEach { a ->
                SelectionContainer { Text("http://$a:${st.port}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyLarge) }
            }
            Text("Deduce wallets on the same network also list it under Mint → Nearby.", style = MaterialTheme.typography.bodySmall)
            Spacer(Modifier.height(4.dp))
            val now = if (st.active > 0uL) " · ${st.active} running now" else ""
            Text("Answered ${st.requests} questions · ${st.inputTokens} tokens in, ${st.outputTokens} out$now", style = MaterialTheme.typography.bodyMedium)
            if (st.failed > 0uL) Text("${st.failed} failed", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
    }
    if (vm.onOwnMint) {
        Text("This wallet uses this mint. Ask in the Chat tab.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
    } else {
        OutlinedButton(enabled = !vm.busy, onClick = { vm.useOwnMint() }, modifier = Modifier.fillMaxWidth()) { Text("Use it in this wallet (free units)") }
    }
    HorizontalDivider()
    Text("Give a friend units", style = MaterialTheme.typography.titleSmall)
    Text("A voucher is a single-use code good only at this mint. They paste it into Buy, like a token.", style = MaterialTheme.typography.bodySmall)
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(voucherSat, { voucherSat = it.filter(Char::isDigit) }, label = { Text("Worth, sat") }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number), modifier = Modifier.width(140.dp))
        Button(enabled = (voucherSat.toULongOrNull() ?: 0uL) > 0uL, onClick = {
            vm.makeVoucher(voucherSat.toULong()) {
                voucher = it
                copy(ctx, it)
                vm.notice = "Voucher copied to clipboard"
            }
        }) { Text("Make voucher") }
    }
    voucherSat.toULongOrNull()?.let { s ->
        val inUnits = s * 1_000_000_000uL / vm.mintSettings.inputMsatPerMtok.toULong()
        val outUnits = s * 1_000_000_000uL / vm.mintSettings.outputMsatPerMtok.toULong()
        Text("Buys $inUnits input or $outUnits output tokens", style = MaterialTheme.typography.bodySmall)
    }
    voucher?.let { SelectionContainer { Text(it, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace) } }
    HorizontalDivider()
    Text("Ecash taken offline", style = MaterialTheme.typography.titleSmall)
    Text(
        "${st.pendingSat} sat waiting to be redeemed (${st.pendingTokens} tokens) · ${st.settledSat} sat redeemed" +
            if (st.lostSat > 0uL) " · ${st.lostSat} sat already spent elsewhere" else "",
        style = MaterialTheme.typography.bodySmall,
        color = if (st.lostSat > 0uL) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface,
    )
    st.unpreparedMints?.takeIf { it.isNotEmpty() }?.let {
        Text("Keys not saved yet for ${it.joinToString()}: their ecash is only taken while they can be reached.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.tertiary)
    }
    Text("Given away in vouchers so far: ${st.voucherSat} sat worth.", style = MaterialTheme.typography.bodySmall)
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton(enabled = !vm.busy && st.pendingTokens > 0u, onClick = { vm.settleOffline() }) { Text("Redeem now") }
        Button(onClick = { vm.stopPhoneMint() }) { Text("Stop the mint") }
    }
}
