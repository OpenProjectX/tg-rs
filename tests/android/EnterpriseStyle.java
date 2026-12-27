package org.telegram.ui;

import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;

// Only the isolated activity harness lacks the full Telegram resource bundle.
final class EnterpriseStyle {
    final int background = 0xffffffff, text = 0xff000000, muted = 0xff666666,
            accent = 0xff006699, button = accent, divider = muted, incoming = background,
            outgoing = 0xffccffcc, inText = text, outText = text;
    final boolean dark = false;
    final int back = android.R.drawable.ic_menu_revert, search = android.R.drawable.ic_menu_search,
            chats = android.R.drawable.ic_dialog_email, contacts = android.R.drawable.ic_menu_myplaces,
            settings = android.R.drawable.ic_menu_preferences, compose = android.R.drawable.ic_menu_edit,
            group = android.R.drawable.ic_menu_add, attach = android.R.drawable.ic_menu_add, send = android.R.drawable.ic_menu_send;

    android.view.View dialog(android.content.Context context, long id, String title,
            String preview, int date, int unread, boolean saved, boolean outgoing) {
        android.widget.LinearLayout row = new android.widget.LinearLayout(context);
        row.setOrientation(android.widget.LinearLayout.VERTICAL);
        for (String value : new String[]{title, preview}) {
            android.widget.TextView label = new android.widget.TextView(context);
            label.setText(value);
            row.addView(label);
        }
        row.setMinimumHeight(120);
        return row;
    }

    Drawable avatar(long id, String title, int size, boolean saved) {
        return new ColorDrawable(accent);
    }
}
