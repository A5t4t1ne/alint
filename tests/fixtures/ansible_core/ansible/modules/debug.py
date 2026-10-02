# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: debug
options:
  msg:
    type: str
  var:
    type: str
  verbosity:
    type: int
'''


def main():
    pass
