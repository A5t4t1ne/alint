# Test fixture for alint: a third-party module whose DOCUMENTATION
# declares the options alint's tests rely on.

DOCUMENTATION = r'''
module: widget
options:
  name:
    type: str
    required: true
  state:
    type: str
    choices: [present, absent]
'''


def main():
    pass
