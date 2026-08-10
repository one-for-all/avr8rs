// Watches a button wired between pin 2 and ground, and mirrors it onto the
// built-in LED. It exercises `digitalRead`: the Arduino core reads the pin
// through the port's PIN register, so the sketch only sees the button if the
// emulated port reports the level driven onto the pin -- and only sees it
// released if the internal pull-up holds the pin high while nothing drives it.

#define buttonPin 2
#define ledPin 13

int wasPressed = -1; // so the first reading always prints

void setup() {
    Serial.begin(9600);
    pinMode(buttonPin, INPUT_PULLUP);
    pinMode(ledPin, OUTPUT);
    Serial.println("ready");
}

void loop() {
    int pressed = digitalRead(buttonPin) == LOW;
    digitalWrite(ledPin, pressed ? HIGH : LOW);

    if (pressed != wasPressed) {
        Serial.println(pressed ? "pressed" : "released");
        wasPressed = pressed;
    }
}
