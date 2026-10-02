# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: uri
options:
  url:
    type: str
    required: true
  method:
    type: str
  follow_redirects:
    type: str
    choices: [all, none, safe, urllib2, 'no', 'yes']
'''


def main():
    pass
