package app.deduce.wallet

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onRoot
import com.github.takahirom.roborazzi.captureRoboImage
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import uniffi.deduce_ffi.BillingFlag
import uniffi.deduce_ffi.CacheTerms
import uniffi.deduce_ffi.ChatReply
import uniffi.deduce_ffi.CompactionAdvice
import uniffi.deduce_ffi.CompactionTerms
import uniffi.deduce_ffi.Direction
import uniffi.deduce_ffi.MintSummary
import uniffi.deduce_ffi.ModelBalance
import uniffi.deduce_ffi.ModelPrice
import uniffi.deduce_ffi.PromptCount

/** Fixed state matching a devnet session, so the screens render without the Rust core. */
class FakeWallet(connected: Boolean = true, cheated: Boolean = false, longPrompt: Boolean = false) : WalletUi {
    override val mintUrl = if (connected) "http://192.168.1.20:3338" else ""
    override val connected = connected
    override val mint = if (!connected) null else MintSummary(
        url = "http://192.168.1.20:3338",
        name = "deduce devnet",
        operator = "devnet",
        jurisdiction = "XX",
        models = listOf(
            // Compaction hints as deduce_billing::compaction derives them for these prices.
            ModelPrice(
                "qwen3-0.6b", 200_000uL, 700_000uL, 2048u, "Qwen/Qwen3-0.6B", CacheTerms(100_000u, 300uL, 16u, 32u),
                CompactionTerms(7u, 16_384uL, 32_768uL, 512uL, 550_214u),
            ),
            ModelPrice(
                "gemma3-4b", 80_000uL, 300_000uL, 512u, "unsloth/gemma-3-4b-it", CacheTerms(100_000u, 300uL, 16u, 32u),
                CompactionTerms(7u, 16_384uL, 32_768uL, 512uL, 560_543u),
            ),
        ),
        acceptedMints = listOf("http://127.0.0.1:38013"),
    )
    override val balances = if (!connected) emptyList() else listOf(
        ModelBalance("qwen3-0.6b", 0uL, 0uL),
        ModelBalance("gemma3-4b", 62_483uL, 16_653uL),
    )
    override val model = if (connected) "gemma3-4b" else ""
    override val busy = false
    override var notice: String? by mutableStateOf(null)
    // Same 384-token system prompt as the last request: 384 cached at 10%.
    override val promptCount =
        if (longPrompt) PromptCount(21_877uL, true, null, 21_504uL, 2_524uL, CompactionAdvice.COMPACT_NOW)
        else PromptCount(418uL, true, null, 384uL, 73uL, CompactionAdvice.KEEP)
    private val honest = ChatReply(
        content = "A Cashu mint issues blind-signed ecash tokens and redeems them, without learning who holds or spends which token.",
        inputTokens = 412uL, outputTokens = 26uL, inputPaid = 412uL, outputPaid = 512uL, change = 486uL, inputChange = 345uL,
        billedPromptTokens = 412uL, cachedTokens = 384uL, billedInput = 67uL, billedOutput = 26uL,
        countExact = true, costMsat = 14uL, problems = emptyList(),
    )
    private val overcharged = honest.copy(
        inputChange = 0uL, cachedTokens = 0uL, billedInput = 412uL, costMsat = 41uL,
        problems = listOf("billed 0 tokens as cached, but this wallet sent the first 384 within the cache TTL"),
    )
    override val flags = if (cheated) listOf(BillingFlag("http://192.168.1.20:3338", "gemma3-4b", 1_797_530_000uL, overcharged.problems)) else emptyList()
    override val history = listOf(
        Exchange("gemma3-4b", "What does a Cashu mint do?", if (cheated) overcharged else honest, null),
        Exchange(
            "gemma3-4b",
            "What is blind signing?",
            ChatReply(
                content = "The mint signs a value it cannot see; the holder unblinds the signature, so the mint cannot link it to the request.",
                inputTokens = 409uL, outputTokens = 31uL, inputPaid = 409uL, outputPaid = 512uL, change = 481uL, inputChange = 0uL,
                billedPromptTokens = 409uL, cachedTokens = 0uL, billedInput = 409uL, billedOutput = 31uL,
                countExact = true, costMsat = 43uL, problems = emptyList(),
            ),
            null,
        ),
        Exchange("gemma3-4b", "Summarize this contract", null, "output cap 4096 needs 4096 gemma3-4b output units, wallet has 16653; lower the cap or buy more"),
    )

    override fun maxOutputFor(m: String) = mint?.models?.firstOrNull { it.model == m }?.maxOutputTokens ?: 512u
    override fun defaultCap(m: String) = minOf(512u, maxOutputFor(m))
    override fun selectModel(m: String) {}
    override fun connect(url: String) {}
    override fun refresh() {}
    override fun buy(model: String, direction: Direction, token: String, done: () -> Unit) {}
    override fun countLater(system: String, prompt: String) {}
    override fun ask(system: String, prompt: String, maxTokens: UInt?, done: () -> Unit) {}
    override fun sendUnits(model: String, direction: Direction, amount: ULong, done: (String) -> Unit) {}
    override fun receiveUnits(token: String, done: () -> Unit) {}
}

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(qualifiers = "w412dp-h915dp-xxhdpi")  // Pixel 10 size
class ScreenshotTest {
    @get:Rule val compose = createComposeRule()

    private fun shot(name: String, wallet: WalletUi, tab: Int, dark: Boolean = false) {
        compose.setContent {
            MaterialTheme(colorScheme = if (dark) darkColorScheme() else lightColorScheme()) { App(wallet, initialTab = tab) }
        }
        compose.onRoot().captureRoboImage("build/outputs/roborazzi/$name.png")
    }

    @Test fun chat() = shot("1-chat", FakeWallet(), 0)
    @Test fun buy() = shot("2-buy", FakeWallet(), 1)
    @Test fun mint() = shot("3-mint", FakeWallet(), 2)
    @Test fun firstRun() = shot("4-first-run", FakeWallet(connected = false), 2)
    @Test fun chatDark() = shot("5-chat-dark", FakeWallet(), 0, dark = true)
    @Test fun mismatchChat() = shot("6-mismatch-chat", FakeWallet(cheated = true), 0)
    @Test fun mismatchMint() = shot("7-mismatch-mint", FakeWallet(cheated = true), 2)
    @Test fun compactionChat() = shot("8-compaction-chat", FakeWallet(longPrompt = true), 0)
}
