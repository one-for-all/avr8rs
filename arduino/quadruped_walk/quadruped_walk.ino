/*
 * quadruped_walk.ino  --  Arduino Nano
 *
 * Four servos, one hip joint per leg. Each leg sweeps in its own plane, so
 * there is no dedicated lift DOF; forward motion comes from an asymmetric
 * trot: diagonal pairs move in antiphase, each leg pushes backwards slowly
 * (stance) and snaps forward quickly (swing). The slow/fast asymmetry is what
 * biases net friction in the forward direction.
 *
 * The tactile switch on D2 toggles the two modes the robot runs on its own:
 * stand still <-> random walk. It boots standing.
 *
 * Serial (115200):
 *   w  walk forward        s  stand / stop
 *   x  walk backward       c  calibration sweep (one leg at a time)
 *   a  steer left          d  steer right       f  steer straight
 *   r  random heading      +  faster            -  slower
 *   [  smaller stride      ]  bigger stride     ?  help
 */

#include <Servo.h>

// ======================= Robot definition =======================
// Edit this block to match the model. Everything else is generic.

enum Leg { LF = 0, LB, RF, RB, NUM_LEGS };

// Signal (orange) wire per leg, from robot.sim.json. LB is on an analog pin:
// A5 is a normal digital output on the Nano, so Servo drives it like any other.
static const uint8_t PIN[NUM_LEGS]    = { 13,  A5,  12,   3 };
//                                        LF   LB   RF   RB
static const int     HOME[NUM_LEGS]   = {  0, 180, 180,   0 };  // pose from the reference sketch
static const int     CENTER[NUM_LEGS] = { 90,  90,  90,  90 };  // mid-travel: legs straight down

// +1 means "increasing the servo angle swings this leg towards the nose".
// If a leg walks the wrong way, flip only its entry here. Values must be +1/-1.
static const int8_t  DIR[NUM_LEGS]    = { -1,  -1,  +1,  +1 };

// Gait phase per leg, 0..1. Diagonal pairs share a phase => trot.
static const float   PHASE[NUM_LEGS]  = { 0.00f, 0.50f, 0.50f, 0.00f };
//                                          LF     LB     RF     RB

// Tactile switch from robot.sim.json: one leg to GND, the other to D2. The
// internal pull-up holds the pin HIGH, so a press reads LOW.
static const uint8_t  BUTTON_PIN  = 2;
static const uint16_t DEBOUNCE_MS = 30;

// A0..A4 are unused (A5 drives LB), so A0 floats and makes a usable noise seed.
static const uint8_t  SEED_PIN    = A0;

static const uint16_t US_MIN = 500, US_MAX = 2500;
static const uint8_t  UPDATE_HZ = 50;

// How long the robot holds one heading before rolling a new one.
static const uint16_t HEADING_MIN_MS = 1500, HEADING_MAX_MS = 4000;
static const float    TURN_MAG = 0.6f;

// ======================= Tunable gait state =======================

static float gAmplitude  = 15.0f;   // degrees of sweep either side of CENTER
static float gPeriodMs   = 900.0f;  // duration of one full gait cycle
static float gStanceFrac = 0.70f;   // share of the cycle spent pushing backwards
static float gTurn       = 0.0f;    // -1..+1, positive steers right
static int   gDirection  = 1;       // +1 forward, -1 backward
static bool  gWalking    = false;
static bool  gRandomHeading = false; // re-roll gTurn on a timer while walking

// ======================= Internals =======================

static Servo servo[NUM_LEGS];
static float legCmd[NUM_LEGS];      // current sweep offset per leg, degrees
static float gPhase = 0.0f;
static unsigned long lastUpdate = 0;
static unsigned long gNextHeadingAt = 0;

// ======================= Switch =======================
// Polled rather than interrupt-driven. pollButton() runs on every loop pass
// (and every millisecond inside waitMs), which is orders of magnitude faster
// than a finger, so an ISR would buy no latency -- it would only move the same
// debounce state into a context where millis() is frozen and where a long ISR
// jitters the Servo library's Timer1 pulses.

static bool          gBtnRaw       = HIGH;  // last level seen, may be bouncing
static bool          gBtnStable    = HIGH;  // level that survived DEBOUNCE_MS
static unsigned long gBtnChangedAt = 0;
static bool          gBtnPressed   = false; // latched press, cleared by taker

static void pollButton() {
  bool raw = digitalRead(BUTTON_PIN);
  unsigned long now = millis();
  if (raw != gBtnRaw) {
    gBtnRaw = raw;
    gBtnChangedAt = now;
    return;
  }
  if (now - gBtnChangedAt < DEBOUNCE_MS) return;
  if (raw != gBtnStable) {
    gBtnStable = raw;
    if (raw == LOW) gBtnPressed = true;      // falling edge = press
  }
}

static bool takeButtonPress() {
  bool p = gBtnPressed;
  gBtnPressed = false;
  return p;
}

// delay() that keeps watching the switch, so a press during a ramp is latched
// instead of dropped.
static void waitMs(uint16_t ms) {
  unsigned long until = millis() + ms;
  while ((long)(millis() - until) < 0) {
    pollButton();
    delay(1);
  }
}

static void writeLeg(uint8_t i, float sweepDeg) {
  float a = CENTER[i] + DIR[i] * sweepDeg;
  if (a < 0.0f)   a = 0.0f;
  if (a > 180.0f) a = 180.0f;
  servo[i].write((int)(a + 0.5f));
}

// Normalised stroke, +1 = fully forward, -1 = fully back.
// Slow linear push through stance, eased fast recovery through swing.
static float stroke(float phase) {
  phase -= floor(phase);
  if (phase < gStanceFrac) {
    float t = phase / gStanceFrac;
    return 1.0f - 2.0f * t;
  }
  float t = (phase - gStanceFrac) / (1.0f - gStanceFrac);
  float s = t * t * (3.0f - 2.0f * t);     // smoothstep
  return -1.0f + 2.0f * s;
}

// Differential stride length is what turns the robot.
static float legAmplitude(uint8_t i) {
  float k = (i == LF || i == LB) ? (1.0f + gTurn) : (1.0f - gTurn);
  if (k < 0.0f) k = 0.0f;
  return gAmplitude * k;
}

static void rampTo(const float target[NUM_LEGS], uint16_t ms) {
  const uint8_t steps = ms / 20;
  float start[NUM_LEGS];
  for (uint8_t i = 0; i < NUM_LEGS; i++) start[i] = legCmd[i];
  for (uint8_t s = 1; s <= steps; s++) {
    float u = (float)s / steps;
    u = u * u * (3.0f - 2.0f * u);
    for (uint8_t i = 0; i < NUM_LEGS; i++) {
      legCmd[i] = start[i] + (target[i] - start[i]) * u;
      writeLeg(i, legCmd[i]);
    }
    waitMs(20);
  }
}

static void stand() {
  float zero[NUM_LEGS] = { 0, 0, 0, 0 };
  rampTo(zero, 600);
}

// Picks the next heading and how long to hold it. Straight is weighted highest
// so the robot wanders rather than spinning on the spot.
static void rollHeading() {
  long r = random(100);
  if      (r < 50) gTurn =  0.0f;
  else if (r < 75) gTurn = -TURN_MAG;
  else             gTurn =  TURN_MAG;
  gNextHeadingAt = millis() + random(HEADING_MIN_MS, HEADING_MAX_MS);
}

// The switch alternates between these two: stand still, or wander.
static void setRandomWalk(bool on) {
  gRandomHeading = on;
  gWalking       = on;
  if (on) {
    gDirection = 1;
    rollHeading();
    Serial.println(F("mode: random walk"));
  } else {
    gTurn = 0.0f;
    Serial.println(F("mode: stand"));
    stand();
  }
  lastUpdate = millis();   // the ramp above ate real time; don't jump the phase
}

// Moves one leg at a time so the sign of DIR[] can be checked visually.
static void calibrate() {
  const char *names[NUM_LEGS] = { "LF", "LB", "RF", "RB" };
  gWalking = false;
  gRandomHeading = false;
  stand();
  for (uint8_t i = 0; i < NUM_LEGS; i++) {
    Serial.print(F("leg ")); Serial.print(names[i]);
    Serial.println(F(": should sweep FORWARD, then BACK, then centre"));
    for (int8_t s = 0; s <= 40; s++)  { writeLeg(i,  s);        waitMs(15); }
    for (int8_t s = 40; s >= -40; s--) { writeLeg(i, s);        waitMs(15); }
    for (int8_t s = -40; s <= 0; s++)  { writeLeg(i, s);        waitMs(15); }
    legCmd[i] = 0.0f;
    waitMs(400);
  }
  Serial.println(F("calibration done"));
}

static void help() {
  Serial.println(F("switch on D2 toggles stand <-> random walk"));
  Serial.println(F("w walk | x back | s stand | a/d/f steer | r random | +/- speed | [/] stride | c calibrate"));
}

// Steering by hand and random headings are mutually exclusive; whichever the
// user asked for last wins.
static void handleSerial() {
  while (Serial.available()) {
    switch (Serial.read()) {
      case 'w': gDirection =  1; gWalking = true;  gRandomHeading = false; Serial.println(F("forward"));  break;
      case 'x': gDirection = -1; gWalking = true;  gRandomHeading = false; Serial.println(F("backward")); break;
      case 's': setRandomWalk(false);                                                                     break;
      case 'r': setRandomWalk(true);                                                                      break;
      case 'a': gTurn = -TURN_MAG; gRandomHeading = false; Serial.println(F("left"));     break;
      case 'd': gTurn =  TURN_MAG; gRandomHeading = false; Serial.println(F("right"));    break;
      case 'f': gTurn =  0.0f;     gRandomHeading = false; Serial.println(F("straight")); break;
      case '+': gPeriodMs = max(300.0f,  gPeriodMs - 100.0f); break;
      case '-': gPeriodMs = min(2000.0f, gPeriodMs + 100.0f); break;
      case '[': gAmplitude = max(5.0f,  gAmplitude - 5.0f);   break;
      case ']': gAmplitude = min(70.0f, gAmplitude + 5.0f);   break;
      case 'c': calibrate(); break;
      case '?': help(); break;
      default: break;
    }
  }
}

// ======================= Arduino entry points =======================

void setup() {
  Serial.begin(115200);

  pinMode(BUTTON_PIN, INPUT_PULLUP);
  gBtnRaw = gBtnStable = digitalRead(BUTTON_PIN);
  randomSeed(analogRead(SEED_PIN));

  for (uint8_t i = 0; i < NUM_LEGS; i++) {
    servo[i].attach(PIN[i], US_MIN, US_MAX);
    servo[i].write(HOME[i]);
    // DIR is +/-1, so multiplying and dividing are the same thing here.
    legCmd[i] = (float)(HOME[i] - CENTER[i]) * DIR[i];
  }
  waitMs(500);

  stand();               // fold up from the reference pose into a stance
  waitMs(300);

  help();
  Serial.println(F("mode: stand"));   // press the switch to start wandering
  takeButtonPress();     // drop anything latched while the servos were ramping
  lastUpdate = millis();
}

void loop() {
  handleSerial();

  pollButton();
  if (takeButtonPress()) setRandomWalk(!gRandomHeading);

  unsigned long now = millis();
  if (now - lastUpdate < (unsigned long)(1000 / UPDATE_HZ)) return;
  float dt = (now - lastUpdate) / 1000.0f;
  lastUpdate = now;

  if (gWalking) {
    if (gRandomHeading && (long)(now - gNextHeadingAt) >= 0) rollHeading();

    gPhase += gDirection * dt * 1000.0f / gPeriodMs;
    gPhase -= floor(gPhase);
    for (uint8_t i = 0; i < NUM_LEGS; i++) {
      legCmd[i] = legAmplitude(i) * stroke(gPhase + PHASE[i]);
      writeLeg(i, legCmd[i]);
    }
  } else {
    for (uint8_t i = 0; i < NUM_LEGS; i++) {
      legCmd[i] += (0.0f - legCmd[i]) * 0.15f;   // ease back to neutral
      writeLeg(i, legCmd[i]);
    }
  }
}
