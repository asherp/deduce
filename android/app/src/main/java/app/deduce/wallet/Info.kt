package app.deduce.wallet

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp

/** Opens every info chip; only the screenshot tests set it, to show what the chips hold. */
val LocalInfoOpen = compositionLocalOf { false }

/** The small ⓘ chip. Tapping it toggles [open]. */
@Composable
fun InfoChip(open: Boolean, onToggle: () -> Unit) {
    Surface(
        onClick = onToggle,
        shape = CircleShape,
        color = if (open) MaterialTheme.colorScheme.secondaryContainer else androidx.compose.ui.graphics.Color.Transparent,
        contentColor = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.size(28.dp),
    ) {
        Icon(Icons.Outlined.Info, contentDescription = if (open) "Hide details" else "Details", modifier = Modifier.padding(5.dp))
    }
}

/** The text an info chip reveals. */
@Composable
fun InfoText(text: String, open: Boolean) {
    AnimatedVisibility(open) {
        Text(
            text,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 2.dp, bottom = 4.dp),
        )
    }
}

/**
 * A line of content followed by an info chip; the explanation shows under it
 * only when the chip is tapped.
 */
@Composable
fun WithInfo(info: String, modifier: Modifier = Modifier, trailing: @Composable RowScope.() -> Unit = {}, content: @Composable RowScope.() -> Unit) {
    var open by rememberSaveable(info) { mutableStateOf(false) }
    val shown = open || LocalInfoOpen.current
    Column(modifier) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            content()
            Spacer(Modifier.width(4.dp))
            InfoChip(shown) { open = !open }
            trailing()
        }
        InfoText(info, shown)
    }
}

/** A title with an info chip beside it. */
@Composable
fun InfoTitle(
    title: String,
    info: String,
    style: TextStyle = MaterialTheme.typography.titleSmall,
    modifier: Modifier = Modifier,
    trailing: @Composable RowScope.() -> Unit = {},
) = WithInfo(info, modifier, trailing) { Text(title, style = style) }
