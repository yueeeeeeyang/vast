package fixture;

public record Score(int points) {
    public int clamp() {
        return points < 0 ? 0 : points;
    }
}
