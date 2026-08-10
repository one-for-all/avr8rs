// Counts button presses with `attachInterrupt` rather than by polling, and
// stops counting once it has seen three of them.
//
// It exercises the external interrupt on pin 2 (INT0): the core arms it by
// writing the trigger into EICRA and unmasking it in EIMSK, so a press only
// reaches `onPress` if the falling edge on the pin raises INT0 and the chip
// jumps to its vector. `detachInterrupt` masks it again.

#define buttonPin 2

volatile unsigned int presses = 0;
unsigned int reported = 0;
bool detached = false;

void onPress() {
    presses++;
}

void setup() {
    Serial.begin(9600);
    pinMode(buttonPin, INPUT_PULLUP);
    attachInterrupt(digitalPinToInterrupt(buttonPin), onPress, FALLING);
    Serial.println("ready");
}

void loop() {
    noInterrupts();
    unsigned int count = presses;
    interrupts();

    if (count != reported) {
        Serial.print("presses: ");
        Serial.println(count);
        reported = count;

        if (count == 3 && !detached) {
            detachInterrupt(digitalPinToInterrupt(buttonPin));
            detached = true;
            Serial.println("detached");
        }
    }
}
