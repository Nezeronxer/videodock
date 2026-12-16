package app.videodock;

import android.accounts.*;
import android.content.Context;
import android.os.Bundle;
import java.io.IOException;
import java.util.concurrent.TimeUnit;
import org.json.*;

public final class Google {
    static final String KEY = "googleAccount";
    static final String TYPE = "com.google";
    static final String SCOPE = "oauth2:https://www.googleapis.com/auth/youtube";
    static final String ERROR = "Google не подтвердил доступ к YouTube. Проверьте аккаунт в настройках VideoDock → Google.";

    public static String request(Context context, String request) throws JSONException, IOException {
        String name = context.getSharedPreferences("dock", 0).getString(KEY, null);
        if (name == null) return request;
        JSONObject spec = new JSONObject(request);
        if (!Links.youtube(spec.getString("url"))) return request;
        try {
            Bundle result = AccountManager.get(context)
                .getAuthToken(new Account(name, TYPE), SCOPE, null, false, null, null)
                .getResult(30, TimeUnit.SECONDS);
            String token = result.getString(AccountManager.KEY_AUTHTOKEN);
            if (token == null || token.isEmpty()) throw new IOException(ERROR);
            // Only the transient child stdin payload may contain the access token.
            return spec.put("youtubeToken", token).toString();
        } catch (Exception e) {
            throw new IOException(ERROR);
        }
    }
}
