package app.videodock;

import java.net.URI;
import java.net.URISyntaxException;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Extracts HTTP(S) links from text shared with or pasted into VideoDock. */
public final class Links {
    private static final Pattern LINK = Pattern.compile("https?://[^\\s<>\\\"']+", Pattern.CASE_INSENSITIVE);

    private Links() {}

    /** Returns valid, credential-free HTTP(S) links in encounter order, without duplicates. */
    public static List<String> parse(String text) {
        Set<String> links = new LinkedHashSet<String>();
        if (text == null || text.length() == 0) {
            return new ArrayList<String>(links);
        }

        Matcher matcher = LINK.matcher(text);
        while (matcher.find()) {
            if (matcher.end() - matcher.start() > 16384)
                continue;
            String candidate = trimPunctuation(matcher.group());
            if (isValid(candidate)) {
                links.add(candidate);
            }
        }
        return new ArrayList<String>(links);
    }

    private static String trimPunctuation(String value) {
        int end = value.length();
        boolean changed;
        do {
            changed = false;
            if (end == 0) {
                break;
            }
            char last = value.charAt(end - 1);
            if (last == '.' || last == ',' || last == '!' || last == '?' || last == ';' || last == ':') {
                end--;
                changed = true;
            } else if (last == ')' && unmatchedClosing(value, end, '(', ')')) {
                end--;
                changed = true;
            } else if (last == ']' && unmatchedClosing(value, end, '[', ']')) {
                end--;
                changed = true;
            } else if (last == '}' && unmatchedClosing(value, end, '{', '}')) {
                end--;
                changed = true;
            }
        } while (changed);
        return value.substring(0, end);
    }

    private static boolean unmatchedClosing(String value, int end, char opening, char closing) {
        int depth = 0;
        for (int i = 0; i < end; i++) {
            char c = value.charAt(i);
            if (c == opening) {
                depth++;
            } else if (c == closing) {
                depth--;
            }
        }
        return depth < 0;
    }

    private static boolean isValid(String value) {
        if (value.length() == 0) {
            return false;
        }
        try {
            URI uri = new URI(value);
            String scheme = uri.getScheme();
            if (scheme == null || !(scheme.equalsIgnoreCase("http") || scheme.equalsIgnoreCase("https"))) {
                return false;
            }
            if (uri.getRawUserInfo() != null || uri.getHost() == null || uri.getHost().length() == 0) {
                return false;
            }
            int port = uri.getPort();
            if (port > 65535) {
                return false;
            }
            return uri.getHost().length() <= 253;
        } catch (URISyntaxException ex) {
            return false;
        }
    }

    static boolean youtube(String url) {
        try {
            String host = new URI(url).getHost();
            if (host == null) return false;
            host = host.toLowerCase(java.util.Locale.ROOT);
            return host.equals("youtube.com") || host.endsWith(".youtube.com") || host.equals("youtu.be")
                || host.equals("youtube-nocookie.com") || host.endsWith(".youtube-nocookie.com");
        } catch (URISyntaxException e) {
            return false;
        }
    }

    public static void main(String[] args) {
        assert youtube("https://m.YouTube.com/shorts/example") && youtube("https://youtu.be/example");
        assert !youtube("https://youtube.com.example.org") && !youtube("https://youtube.com@evil.org");
        assert parse(null).isEmpty();
        assert parse(
            "Shared: https://example.com/watch?v=abc&list=xyz.\nhttps://example.com/watch?v=abc&list=xyz")
            .equals(java.util.Collections.singletonList("https://example.com/watch?v=abc&list=xyz"));
        assert parse("Try (http://example.org/path), then https://example.net/a(b).")
            .equals(java.util.Arrays.asList("http://example.org/path", "https://example.net/a(b)"));
        assert parse("http://user:secret@example.com/ https://bad..host/ https://example.com/%GG").isEmpty();
        assert parse("ftp://example.com http://example.com:70000/").isEmpty();
        assert parse("https://www.youtube.com/watch?v=f4_EZQyDTCY&list=RDf4_EZQyDTCY")
            .equals(java.util.Collections.singletonList("https://www.youtube.com/watch?v=f4_EZQyDTCY&list=RDf4_EZQyDTCY"));
        assert parse("https://youtu.be/f4_EZQyDTCY?list=RDf4_EZQyDTCY")
            .equals(java.util.Collections.singletonList("https://youtu.be/f4_EZQyDTCY?list=RDf4_EZQyDTCY"));
    }
}
