package org.ts6mobile.feature

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

@Composable
internal fun Profile(
    name: String,
    identity: Member,
    server: String,
    inCall: Boolean,
    selectedTab: ProfileTab,
    chooseTab: (ProfileTab) -> Unit,
    back: () -> Unit,
    edit: () -> Unit,
    settings: () -> Unit,
) {
    val p = LocalPalette.current
    Column(Modifier.fillMaxSize()) {
        PageTitle(
            "Your profile",
            "Local demo",
            leading = { GlyphButton(Glyph.Back, "Back", back) },
            trailing = { GlyphButton(Glyph.Settings, "Settings", settings) },
        )
        Column(Modifier.weight(1f).verticalScroll(rememberScrollState())) {
            Box(Modifier.fillMaxWidth().height(204.dp)) {
                RidgeArt(Modifier.fillMaxWidth().height(166.dp))
                Avatar(
                    identity.portrait,
                    Modifier.align(Alignment.BottomStart).padding(start = 16.dp).size(86.dp)
                        .border(4.dp, p.canvas, CircleShape).padding(4.dp),
                )
            }
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(name, style = MaterialTheme.typography.headlineSmall, modifier = Modifier.semantics { heading() })
                Text(
                    "$server / ${if (inCall) "In demo voice" else "Demo identity"}",
                    color = if (inCall) p.live else p.secondary, style = MaterialTheme.typography.bodyLarge,
                )
                MainButton("Edit profile", edit, Modifier.fillMaxWidth())
            }
            Row(Modifier.fillMaxWidth().selectableGroup().padding(horizontal = 12.dp)) {
                ProfileTab.entries.forEach { tab ->
                    val chosen = selectedTab == tab
                    Column(
                        Modifier.weight(1f).defaultMinSize(minHeight = 48.dp)
                            .selectable(selected = chosen, role = Role.Tab) { chooseTab(tab) },
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center,
                    ) {
                        Text(
                            tab.label, color = if (chosen) p.accent else p.secondary,
                            style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(6.dp),
                        )
                        Box(Modifier.fillMaxWidth().height(2.dp).background(if (chosen) p.accent else Color.Transparent))
                    }
                }
            }
            Rule()
            if (selectedTab == ProfileTab.Profile) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    SectionLabel("SAMPLE SERVER PROFILE", Modifier.semantics { heading() })
                    Text("$name · ${identity.detail}", style = MaterialTheme.typography.bodyLarge)
                    Rule()
                    SectionLabel("LOCAL TO THIS PREVIEW", Modifier.semantics { heading() })
                    Text("Sunset banner", style = MaterialTheme.typography.bodyLarge)
                    Text("Apricot accent", style = MaterialTheme.typography.bodyLarge)
                }
            } else {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    SectionLabel("DEMO IDENTITY", Modifier.semantics { heading() })
                    Text(name, style = MaterialTheme.typography.titleMedium)
                    Text(
                        "$server · Sample ${identity.detail.replaceFirstChar { it.lowercase() }}",
                        color = p.secondary, style = MaterialTheme.typography.bodyLarge,
                    )
                }
            }
        }
    }
}

@Composable
internal fun Settings(
    query: String,
    search: (String) -> Unit,
    appearance: Appearance,
    chooseAppearance: (Appearance) -> Unit,
    micAllowed: Boolean,
    openMic: () -> Unit,
    openConnection: () -> Unit,
    openIdentity: () -> Unit,
    back: () -> Unit,
) = BoxWithConstraints(Modifier.fillMaxSize()) {
    val p = LocalPalette.current
    val short = maxHeight < 240.dp
    var appearanceExpanded by remember { mutableStateOf(false) }
    val voice = listOf(
        Setting("Microphone", if (micAllowed) "Demo permission on" else "Demo permission off", Glyph.Mic, openMic, "audio permissions"),
        Setting("Demo connection", "Online and offline scenarios", Glyph.Room, openConnection, "connection loss reconnect"),
    )
    val personal = listOf(
        Setting("Identities", "Sample server identity", Glyph.Messages, openIdentity, "profile nickname"),
        Setting("Appearance", appearance.label, Glyph.Mountain, { appearanceExpanded = !appearanceExpanded }, "dark light theme system accessibility"),
    )
    val groups = mapOf("VOICE" to voice, "PERSONAL" to personal).mapValues { (_, settings) ->
        settings.filter { it.matches(query.trim()) }
    }.filterValues { it.isNotEmpty() }
    Column(Modifier.fillMaxSize()) {
        if (!short) PageTitle("Settings", "Local demo", leading = { GlyphButton(Glyph.Back, "Back", back) })
        Row(
            Modifier.fillMaxWidth().padding(start = if (short) 8.dp else 16.dp, end = 16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (short) GlyphButton(Glyph.Back, "Back", back)
            Finder(query, search, "Find a setting", Modifier.weight(1f), short = short, showSearchIcon = !short)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(top = if (short) 4.dp else 12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (short) Text(
                "Settings",
                modifier = Modifier.padding(horizontal = 16.dp).semantics { heading() },
                style = MaterialTheme.typography.titleMedium,
            )
            if (groups.isEmpty()) EmptyState("No settings found", "Try microphone, identity or appearance.")
            groups.forEach { (group, settings) ->
                SectionLabel(group, Modifier.padding(horizontal = 16.dp, vertical = 8.dp).semantics { heading() })
                settings.forEach { item ->
                    LabeledRow(item.title, item.detail, item.glyph, item.action)
                    if (item.title == "Appearance" && (appearanceExpanded || query.isNotBlank())) {
                        Column(Modifier.fillMaxWidth().selectableGroup().background(p.field).padding(horizontal = 16.dp)) {
                            Appearance.entries.forEach { mode ->
                                Row(
                                    Modifier.fillMaxWidth().defaultMinSize(minHeight = 48.dp)
                                        .selectable(selected = appearance == mode, role = Role.RadioButton) { chooseAppearance(mode) }
                                        .padding(horizontal = 12.dp, vertical = 8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    Text(mode.label, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                                    if (appearance == mode) Symbol(Glyph.Check, tint = p.accent)
                                }
                            }
                        }
                    }
                    Rule(Modifier.padding(horizontal = 16.dp))
                }
            }
        }
    }
}

private data class Setting(
    val title: String,
    val detail: String,
    val glyph: Glyph,
    val action: () -> Unit,
    val keywords: String,
) {
    fun matches(query: String) =
        title.contains(query, ignoreCase = true) ||
            detail.contains(query, ignoreCase = true) ||
            keywords.contains(query, ignoreCase = true)
}
