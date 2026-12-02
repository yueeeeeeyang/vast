package fixture;

public final class Kind {
    public static String describe(Object value) {
        return switch (value) {
            case String text -> text.trim();
            case Integer number -> number.toString();
            default -> "other";
        };
    }
}
