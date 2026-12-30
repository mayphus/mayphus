package org.mayphus.node;

import java.util.function.Consumer;

/**
 * Pure-Java Goertzel DTMF detector for 16 kHz mono signed 16-bit little-endian PCM.
 * Detects ITU-T Q.23/Q.24 dual-tone keypad digits in cellular call downlink audio with
 * twist, SNR, and second-harmonic checks to avoid speech false positives.
 */
final class DtmfDetector {
    private static final double[] ROW_FREQS = { 697.0, 770.0, 852.0, 941.0 };
    private static final double[] COL_FREQS = { 1209.0, 1336.0, 1477.0, 1633.0 };
    private static final char[][] KEYPAD = {
        { '1', '2', '3', 'A' },
        { '4', '5', '6', 'B' },
        { '7', '8', '9', 'C' },
        { '*', '0', '#', 'D' },
    };

    private static final int BLOCK_SAMPLES = 400; // 25 ms @ 16 kHz (40 Hz bin width)
    private static final double MIN_BLOCK_MEAN_SQ = 60_000.0; // ~245 RMS (~ -42 dBFS)
    private static final double MIN_PEAK_RATIO = 4.0; // >= 6 dB over 2nd strongest row/col
    private static final double MIN_TONE_ENERGY_FRAC = 0.45; // >= 45% of total block energy
    private static final double MAX_TWIST_RATIO = 6.5; // ~8 dB max row/col imbalance
    private static final double MIN_HARMONIC_RATIO = 4.0; // fundamental >= 6 dB over 2nd harmonic
    private static final int HITS_TO_TRIGGER = 2; // 50 ms sustained tone
    private static final int MISSES_TO_RELEASE = 2; // 50 ms gap before re-arming

    private final double[] rowCoeff = new double[4];
    private final double[] colCoeff = new double[4];
    private final double[] rowHarmCoeff = new double[4];
    private final double[] colHarmCoeff = new double[4];
    private final double[] block = new double[BLOCK_SAMPLES];
    private int blockPos = 0;

    private char candidate = 0;
    private int consecHits = 0;
    private char activeDigit = 0;
    private int missCount = 0;
    private boolean lastBlockTone = false;

    DtmfDetector(int sampleRate) {
        double fs = sampleRate > 0 ? sampleRate : 16000.0;
        for (int i = 0; i < 4; i++) {
            rowCoeff[i] = 2.0 * Math.cos(2.0 * Math.PI * ROW_FREQS[i] / fs);
            colCoeff[i] = 2.0 * Math.cos(2.0 * Math.PI * COL_FREQS[i] / fs);
            rowHarmCoeff[i] = 2.0 * Math.cos(2.0 * Math.PI * (2.0 * ROW_FREQS[i]) / fs);
            colHarmCoeff[i] = 2.0 * Math.cos(2.0 * Math.PI * (2.0 * COL_FREQS[i]) / fs);
        }
    }

    /** Returns true while a DTMF tone is actively being received (useful for muting uplink beeps). */
    boolean isToneActive() {
        return lastBlockTone || activeDigit != 0;
    }

    /** Feed little-endian PCM16 bytes; invokes {@code onDigit} once per detected keypress. */
    void feed(byte[] pcmLe, int len, Consumer<Character> onDigit) {
        int samples = len / 2;
        for (int i = 0; i < samples; i++) {
            short s = (short) ((pcmLe[i * 2] & 0xFF) | (pcmLe[i * 2 + 1] << 8));
            block[blockPos++] = s;
            if (blockPos == BLOCK_SAMPLES) {
                char detected = analyzeBlock();
                blockPos = 0;
                updateState(detected, onDigit);
            }
        }
    }

    private void updateState(char detected, Consumer<Character> onDigit) {
        lastBlockTone = detected != 0;
        if (detected != 0) {
            missCount = 0;
            if (detected == candidate) {
                consecHits++;
            } else {
                candidate = detected;
                consecHits = 1;
            }
            if (consecHits == HITS_TO_TRIGGER && activeDigit == 0) {
                activeDigit = detected;
                if (onDigit != null) {
                    onDigit.accept(detected);
                }
            }
        } else {
            candidate = 0;
            consecHits = 0;
            if (activeDigit != 0) {
                missCount++;
                if (missCount >= MISSES_TO_RELEASE) {
                    activeDigit = 0;
                    missCount = 0;
                }
            }
        }
    }

    private char analyzeBlock() {
        double mean = 0.0;
        for (int i = 0; i < BLOCK_SAMPLES; i++) {
            mean += block[i];
        }
        mean /= BLOCK_SAMPLES;

        double sumSq = 0.0;
        for (int i = 0; i < BLOCK_SAMPLES; i++) {
            double v = block[i] - mean;
            block[i] = v;
            sumSq += v * v;
        }
        if (sumSq / BLOCK_SAMPLES < MIN_BLOCK_MEAN_SQ) {
            return 0;
        }

        int bestRow = -1;
        double row1 = 0.0;
        double row2 = 0.0;
        for (int r = 0; r < 4; r++) {
            double p = goertzelPower(rowCoeff[r]);
            if (p > row1) {
                row2 = row1;
                row1 = p;
                bestRow = r;
            } else if (p > row2) {
                row2 = p;
            }
        }

        int bestCol = -1;
        double col1 = 0.0;
        double col2 = 0.0;
        for (int c = 0; c < 4; c++) {
            double p = goertzelPower(colCoeff[c]);
            if (p > col1) {
                col2 = col1;
                col1 = p;
                bestCol = c;
            } else if (p > col2) {
                col2 = p;
            }
        }

        if (bestRow < 0 || bestCol < 0) {
            return 0;
        }
        if (row1 < MIN_PEAK_RATIO * row2 || col1 < MIN_PEAK_RATIO * col2) {
            return 0;
        }
        double twist = row1 > col1 ? (row1 / Math.max(col1, 1e-9)) : (col1 / Math.max(row1, 1e-9));
        if (twist > MAX_TWIST_RATIO) {
            return 0;
        }
        // Parseval normalization: a single tone of power P has Goertzel output ~ (N/2) * sumSq_tone.
        double toneFrac = (2.0 * (row1 + col1)) / (BLOCK_SAMPLES * sumSq);
        if (toneFrac < MIN_TONE_ENERGY_FRAC) {
            return 0;
        }
        double rowHarm = goertzelPower(rowHarmCoeff[bestRow]);
        double colHarm = goertzelPower(colHarmCoeff[bestCol]);
        if (row1 < MIN_HARMONIC_RATIO * rowHarm || col1 < MIN_HARMONIC_RATIO * colHarm) {
            return 0;
        }
        return KEYPAD[bestRow][bestCol];
    }

    private double goertzelPower(double coeff) {
        double s0 = 0.0;
        double s1 = 0.0;
        double s2 = 0.0;
        for (int i = 0; i < BLOCK_SAMPLES; i++) {
            s0 = block[i] + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        return s1 * s1 + s2 * s2 - coeff * s1 * s2;
    }
}
