import java.util.ArrayList;
import java.util.List;

/** A store for the blocks of a voxel world: each block is a few bits that point into a palette. */
public class BlockStorage {
    enum Block {
        AIR(false, 0),
        STONE(true, 15),
        DIRT(true, 5),
        GRASS(true, 6),
        WATER(false, 1),
        ORE(true, 30);

        private final boolean solid;
        private final int hardness;

        Block(boolean solid, int hardness) {
            this.solid = solid;
            this.hardness = hardness;
        }

        boolean isSolid() {
            return solid;
        }

        int hardness() {
            return hardness;
        }
    }

    /** Numbers of a few bits each, packed into longs. No number is split between two longs. */
    static final class BitArray {
        private final long[] data;
        private final int bits;
        private final int perLong;
        private final long mask;
        private final int size;

        BitArray(int bits, int size) {
            if (bits < 1 || bits > 32) {
                throw new IllegalArgumentException("bits: " + bits);
            }
            this.bits = bits;
            this.size = size;
            this.perLong = 64 / bits;
            this.mask = (1L << bits) - 1;
            this.data = new long[(size + perLong - 1) / perLong];
        }

        int get(int index) {
            int cell = index / perLong;
            return (int) (data[cell] >>> (index - cell * perLong) * bits & mask);
        }

        /** Returns the number that was there before. */
        int set(int index, int value) {
            int cell = index / perLong, shift = (index - cell * perLong) * bits;
            long old = data[cell];
            data[cell] = old & ~(mask << shift) | (value & mask) << shift;
            return (int) (old >>> shift & mask);
        }

        long checksum() {
            long h = 1125899906842597L;
            for (long x : data) {
                h = 31 * h + (x ^ x >>> 32);
            }
            return h;
        }
    }

    static class Section {
        static final int SIZE = 16;

        private final List<Block> palette = new ArrayList<>();
        private BitArray cells = new BitArray(1, SIZE * SIZE * SIZE);
        private int solid;

        Section() {
            palette.add(Block.AIR);
        }

        private static int index(int x, int y, int z) {
            return (y << 4 | z) << 4 | x;
        }

        Block get(int x, int y, int z) {
            return palette.get(cells.get(index(x, y, z)));
        }

        void set(int x, int y, int z, Block block) {
            int id = palette.indexOf(block);
            if (id < 0) {
                id = palette.size();
                palette.add(block);
                if (id >= 1 << cells.bits) {
                    grow();
                }
            }
            int old = cells.set(index(x, y, z), id);
            // Count the solid blocks, so that empty sections can be skipped.
            if (palette.get(old).isSolid()) solid--;
            if (block.isSolid()) solid++;
        }

        private void grow() {
            BitArray wider = new BitArray(cells.bits + 1, cells.size);
            for (int i = 0; i < cells.size; i++) {
                wider.set(i, cells.get(i));
            }
            cells = wider;
        }
    }

    static int noise(int x, int z) {
        int h = x * 374761393 + z * 668265263;
        h = (h ^ h >>> 13) * 1274126177;
        return (h ^ h >> 16) & 7;
    }

    static Block pick(int x, int y, int z, int height) {
        if (y > height) return y <= 6 ? Block.WATER : Block.AIR;
        if (y == height) return Block.GRASS;
        return y > height - 3 ? Block.DIRT : (x * 7 + y * 13 + z * 5) % 23 == 0 ? Block.ORE : Block.STONE;
    }

    public static void main(String[] args) {
        Section s = new Section();
        for (int x = 0; x < Section.SIZE; x++) {
            for (int z = 0; z < Section.SIZE; z++) {
                int height = 4 + noise(x, z);
                for (int y = 0; y < Section.SIZE; y++) {
                    Block b = pick(x, y, z, height);
                    if (b != Block.AIR) s.set(x, y, z, b);
                }
            }
        }
        // Dig a tunnel.
        for (int x = 0; x < 16; x++) s.set(x, 3, 8, Block.AIR);

        int[] counts = new int[Block.values().length];
        int work = 0;
        for (int i = 0; i < 4096; i++) {
            Block b = s.get(i & 15, i >> 8, i >> 4 & 15);
            counts[b.ordinal()]++;
            work += b.hardness();
        }
        for (Block b : Block.values()) {
            System.out.println(b + ": " + counts[b.ordinal()]);
        }
        System.out.printf("%d bits, %d solid, work %,d%n", s.cells.bits, s.solid, work);
        System.out.println(Long.toHexString(s.cells.checksum()));
    }
}
