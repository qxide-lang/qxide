import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** A tree of named values with a text form, and a parser that reads the text back. */
public class TagTree {
    interface Tag {
        void write(StringBuilder out, int depth);

        /** How many values there are in this tag, with itself. */
        default int count() {
            return 1;
        }
    }

    record IntTag(int value) implements Tag {
        @Override
        public void write(StringBuilder out, int depth) {
            out.append(value);
        }
    }

    record TextTag(String value) implements Tag {
        @Override
        public void write(StringBuilder out, int depth) {
            out.append('"');
            for (int i = 0; i < value.length(); i++) {
                char c = value.charAt(i);
                if (c == '"' || c == '\\') out.append('\\');
                out.append(c);
            }
            out.append('"');
        }
    }

    static class ListTag implements Tag {
        private final List<Tag> items = new ArrayList<>();

        ListTag add(Tag tag) {
            items.add(tag);
            return this;
        }

        @Override
        public void write(StringBuilder out, int depth) {
            out.append('[');
            String gap = "";
            for (Tag t : items) {
                out.append(gap);
                t.write(out, depth);
                gap = ", ";
            }
            out.append(']');
        }

        @Override
        public int count() {
            int n = 1;
            for (Tag t : items) n += t.count();
            return n;
        }

        @Override
        public boolean equals(Object o) {
            return o instanceof ListTag other && items.equals(other.items);
        }

        @Override
        public int hashCode() {
            return items.size();
        }
    }

    static class GroupTag implements Tag {
        private final Map<String, Tag> entries = new LinkedHashMap<>();

        GroupTag put(String name, Tag value) {
            entries.put(name, value);
            return this;
        }

        GroupTag put(String name, int value) {
            return put(name, new IntTag(value));
        }

        GroupTag put(String name, String value) {
            return put(name, new TextTag(value));
        }

        Tag get(String name) {
            return entries.get(name);
        }

        int getInt(String name, int otherwise) {
            return get(name) instanceof IntTag t ? t.value() : otherwise;
        }

        @Override
        public void write(StringBuilder out, int depth) {
            if (entries.isEmpty()) {
                out.append("{}");
                return;
            }
            out.append("{\n");
            for (Map.Entry<String, Tag> e : entries.entrySet()) {
                out.append("  ".repeat(depth + 1)).append(e.getKey()).append(": ");
                e.getValue().write(out, depth + 1);
                out.append('\n');
            }
            out.append("  ".repeat(depth)).append('}');
        }

        @Override
        public int count() {
            int n = 1;
            for (Tag t : entries.values()) n += t.count();
            return n;
        }

        @Override
        public boolean equals(Object o) {
            if (!(o instanceof GroupTag)) return false;
            GroupTag other = (GroupTag) o;
            if (entries.size() != other.entries.size()) return false;
            for (String name : entries.keySet()) {
                if (!get(name).equals(other.get(name))) return false;
            }
            return true;
        }

        @Override
        public int hashCode() {
            return entries.size();
        }
    }

    static class Parser {
        private final String text;
        private int pos;

        Parser(String text) {
            this.text = text;
        }

        Tag read() {
            char c = peek();
            switch (c) {
                case '{':
                    return group();
                case '[':
                    return list();
                case '"':
                    return new TextTag(quoted());
                default:
                    if (c == '-' || Character.isDigit(c)) return number();
                    throw new IllegalStateException("unexpected '" + c + "' at " + pos);
            }
        }

        private char peek() {
            while (pos < text.length() && (Character.isWhitespace(text.charAt(pos)) || text.charAt(pos) == ',')) {
                pos++;
            }
            return pos < text.length() ? text.charAt(pos) : '\0';
        }

        private void expect(char c) {
            if (peek() != c) throw new IllegalStateException(c + " expected at " + pos);
            pos++;
        }

        private Tag group() {
            GroupTag out = new GroupTag();
            expect('{');
            while (peek() != '}') {
                int start = pos;
                while (Character.isLetterOrDigit(text.charAt(pos))) pos++;
                String name = text.substring(start, pos);
                expect(':');
                out.put(name, read());
            }
            pos++;
            return out;
        }

        private Tag list() {
            ListTag out = new ListTag();
            expect('[');
            while (peek() != ']') out.add(read());
            pos++;
            return out;
        }

        private String quoted() {
            StringBuilder out = new StringBuilder();
            char c;
            while ((c = text.charAt(++pos)) != '"') {
                out.append(c == '\\' ? text.charAt(++pos) : c);
            }
            pos++;
            return out.toString();
        }

        private Tag number() {
            int sign = 1, n = 0;
            if (text.charAt(pos) == '-') {
                sign = -1;
                pos++;
            }
            while (pos < text.length() && Character.isDigit(text.charAt(pos))) {
                n = n * 10 + (text.charAt(pos++) - '0');
            }
            return new IntTag(sign * n);
        }
    }

    static String text(Tag tag) {
        StringBuilder out = new StringBuilder();
        tag.write(out, 0);
        return out.toString();
    }

    public static void main(String[] args) {
        GroupTag player = new GroupTag().put("name", "Ann \"Ace\"").put("level", 7);
        ListTag bag = new ListTag();
        for (int i = 1; i <= 3; i++) {
            bag.add(new GroupTag().put("id", "item" + i).put("count", i * i));
        }
        player.put("bag", bag).put("none", new GroupTag());
        String text = text(player);
        System.out.println(text);

        GroupTag again = (GroupTag) new Parser(text).read();
        System.out.println(text(again).equals(text) + " " + again.equals(player) + " " + (again == player));
        again.put("level", 8);
        System.out.println(again.getInt("level", 0) + " " + again.getInt("name", 100) + " " + again.equals(player));
        ((ListTag) again.get("bag")).add(new IntTag(-5));
        System.out.println(player.count() + " " + again.count());

        System.out.println(text(new Parser("[1, -23, {a: [\"x\\\\y\"]}, []]").read()));
        new Parser("{a: ?}").read();
    }
}
